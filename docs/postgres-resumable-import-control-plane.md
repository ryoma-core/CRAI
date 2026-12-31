# Resumable SQLite Import Control Plane

Migration `0011_resumable_import_control_plane.sql` adds durable metadata
for a future importer. It does not copy data or approve ownership.

## Table run registration

A table run requires an explicit target schema/table, import mode, and source
schema fingerprint. A foreign key ties it to the current SQLite source catalog.
The import mode must be one of `copy`, `rebuild`, `exclude`, or
`provenance_only`. Only `copy` should create row-copy batches.

## Batch ledger

Each committed batch has a monotonically unique batch number per migration
key, source-key boundaries, row counts, and optional source/target SHA-256
checksums. A retry must first inspect the ledger and resume after the last
committed source key; it must not assume that an interrupted batch committed.

## Validation evidence

Validation results are append-only and distinguish passed, failed, and
inconclusive checks. A table must not be marked completed until required
row-count, checksum, primary-key, and foreign-key checks have passed according
to the migration policy.

## Safety boundary

The schema intentionally does not provide a generic SQL executor. Dynamic
target identifiers and type conversions must be generated from reviewed
contracts and safely quoted by an importer. The SQLite source remains
authoritative until data parity and rollback criteria are met.
