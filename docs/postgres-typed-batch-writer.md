# PostgreSQL Typed Batch Writer

The backend now exposes two low-level writer APIs:

- `write_typed_import_batch`: typed, parameter-bound INSERT with quoted
  identifiers and primary-key conflict handling.
- `write_and_checkpoint_import_batch`: performs the target INSERT, batch
  ledger append, and migration checkpoint update in one PostgreSQL transaction.

The checkpoint API rejects empty or mismatching source/target checksums and
requires sequential batch numbers under a row lock. It supports replay through
primary-key upsert semantics. It does not read SQLite, calculate the target
checksum itself, or choose a source key order; those remain importer
orchestrator responsibilities.

Operational constraints:
- Target tables and PK constraints must already exist.
- Source and target checksums must be calculated over equivalent canonical
  representations. This API refuses a mismatch but does not independently
  prove the caller computed them correctly.
- The writer is not wired into CRAI startup or an automatic migration job.
- Batch sizing must stay below PostgreSQL bind-parameter limits; the caller
  must split large batches.
- No SQLite source is modified or deleted.
