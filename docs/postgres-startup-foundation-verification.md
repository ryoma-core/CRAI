# PostgreSQL Startup Foundation Verification

When `CRAI_POSTGRES_URL` is configured, startup now verifies the SQLx
migration version is at least 14, all six bounded-context schemas exist, and
the core SQLite inventory, ownership review, import-run ledger and DDL approval
tables exist. It also rejects failed SQLx migration records.

This is intentionally only a foundation-readiness check. It does not claim
that PostgreSQL domain repositories are active or that SQLite can be removed.
The existing SQLite pools remain authoritative until repository cutover and
data parity are independently completed.
