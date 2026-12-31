# Resumable SQLite Import Checkpoint

This increment adds:
- `ImportCheckpoint` and `load_import_checkpoint`, which read the durable
  migration state, derive the next batch number, and reject a changed source
  schema fingerprint.
- `sqlite_batch_last_key`, which extracts the final composite PK from the
  last ordered source row.
- `sqlite_key_to_json`, which serializes cursor values with explicit SQLite
  storage-class tags. REAL values are stored as their IEEE-754 bit pattern and
  BLOB values as hex.

Writer hardening also rejects duplicate columns/PK entries and batches above a
conservative 60,000 bind-parameter budget. Empty batches cannot advance a
checkpoint.

The caller still must decode the typed JSON cursor back to `SqliteCell`, use
the source table's reviewed PK order, and coordinate table-level validation.
No automatic importer or destructive SQLite cleanup is enabled.
