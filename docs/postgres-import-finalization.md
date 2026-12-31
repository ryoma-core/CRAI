# Import Finalization and Batch Checksum Gate

Table finalization now derives checksum parity from the immutable batch ledger.
Every batch is written only after target rows are read back by source primary
key and their canonical SHA-256 matches. Final validation checks that every
committed ledger row has both checksums, they match, and ledger row totals
equal the current source and target table counts.

`finalize_reviewed_sqlite_table_import` transitions a running run to
validating, records row-count, PK, FK-count and batch-checksum evidence, then
calls the existing completion gate. Any failed or inconclusive validation
prevents completion.

FK validation remains a count comparison, not semantic FK mapping or full
referential-integrity proof. The expected FK count must come from the reviewed
source contract. The target table must not be modified concurrently during
migration/finalization.
