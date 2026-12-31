# SQLite Keyset Reader and PostgreSQL Batch Checkpoint

## SQLite reader

`fetch_sqlite_keyset_batch` reads a bounded batch ordered by the reviewed
primary-key column list. A composite cursor is expanded into a lexicographic
predicate (k1 > v1) OR (k1 = v1 AND k2 > v2), and all cursor values are bound
parameters. Identifiers are double-quoted with embedded quotes escaped.

The reader rejects missing PK metadata, NULL cursor components, invalid
selected-column contracts, and batch sizes outside 1..=1000. The source table
must have a stable, unique primary key. It does not use OFFSET.

## PostgreSQL writer/checkpoint

The transactional writer records data and checkpoint in one PostgreSQL
transaction. A matching canonical checksum is required. Primary-key-only
tables use ON CONFLICT DO NOTHING. Other tables use primary-key upsert.

## Remaining integration boundary

These functions are primitives, not an automatic migration runner. A caller
must resolve the reviewed table contract, establish target DDL, read source
batches, derive cursor values from the returned rows, calculate source and
target checksums with the same canonical encoding, and run final table-level
parity checks. No startup import is enabled by this change.
