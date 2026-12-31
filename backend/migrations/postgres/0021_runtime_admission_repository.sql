CREATE TABLE IF NOT EXISTS runtime.runtime_admission_limits (
    endpoint_key TEXT PRIMARY KEY,
    max_in_flight INTEGER NOT NULL CHECK (max_in_flight BETWEEN 1 AND 16),
    updated_at_unix BIGINT NOT NULL
);
CREATE TABLE IF NOT EXISTS runtime.runtime_admission_waiters (
    waiter_id TEXT PRIMARY KEY,
    endpoint_key TEXT NOT NULL,
    expires_at_unix BIGINT NOT NULL,
    priority INTEGER NOT NULL DEFAULT 1 CHECK (priority BETWEEN 0 AND 2),
    enqueued_at_unix BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_runtime_admission_waiters_order
    ON runtime.runtime_admission_waiters(endpoint_key,priority DESC,enqueued_at_unix,waiter_id);
CREATE TABLE IF NOT EXISTS runtime.runtime_admission_leases (
    endpoint_key TEXT NOT NULL,
    slot_index INTEGER NOT NULL CHECK (slot_index BETWEEN 0 AND 15),
    lease_id TEXT NOT NULL UNIQUE,
    expires_at_unix BIGINT NOT NULL,
    created_at_unix BIGINT NOT NULL,
    PRIMARY KEY(endpoint_key,slot_index)
);
CREATE INDEX IF NOT EXISTS idx_runtime_admission_leases_expiry
    ON runtime.runtime_admission_leases(expires_at_unix);
