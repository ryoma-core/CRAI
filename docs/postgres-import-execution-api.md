# Import Execution API Contract

The backend PostgreSQL module now exposes guarded control-plane operations:

- `register_reviewed_table_import` requires a current source catalog entry and
  a human review with matching owner schema and import mode. It captures the
  current schema fingerprint. It does not generate DDL or copy data.
- `record_import_batch` serializes updates by locking the table-run row,
  enforces sequential batch numbers and equal read/write counts, then commits
  the immutable batch ledger and resume checkpoint in one transaction.
- `record_import_validation` appends parity evidence.
- `complete_table_import` refuses completion unless row_count, checksum,
  primary_key, and foreign_key validations all passed, no validation failed
  or is inconclusive, and aggregate rows_read equals rows_written.

The actual row-copy engine is intentionally not enabled: a safe importer still
needs reviewed target DDL, deterministic source-key ordering, typed SQLite
value handling, target identifier quoting, and per-table rollback/replay
semantics. These APIs are the guardrails the importer must use rather than
allowing it to mutate checkpoints ad hoc.
