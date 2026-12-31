# Reviewed SQLite Table Import Orchestrator

`import_reviewed_sqlite_table` is the first end-to-end table importer:
1. Loads a durable checkpoint and checks the expected source fingerprint.
2. Loads selected columns and PK order from the inventoried SQLite contract.
3. Reads bounded SQLite batches using PK keyset pagination.
4. Upserts typed values into the approved PostgreSQL target.
5. Reads back rows by their source PK values and computes a canonical checksum.
6. Persists the batch ledger and cursor only after checksum equality.
7. Repeats until the source keyset is exhausted.

A crash after target upsert but before checkpoint is recoverable: the next run
replays that batch through PK upsert. The implementation requires a non-empty
PK and an existing target table with a matching unique/primary-key constraint.
It does not create DDL or enable itself at startup.

Important limitation: this implementation currently supports PostgreSQL target
types int2/int4/int8, float4/float8, text/varchar/bpchar/name and bytea. NUMERIC,
boolean, date/time, UUID, JSON, arrays, enums and custom types are rejected.
Target collation and SQLite comparison semantics for text keys must be reviewed.
The target readback is not transactionally isolated with the upsert/checkpoint
sequence, so concurrent external writes to the target table must be excluded
during migration. Batch ledger/checkpoint is still atomic after parity passes.
