# Import Lifecycle Controls

The import control plane now has explicit helpers for:
- decoding a durable composite SQLite cursor without losing INTEGER/REAL/TEXT/
  BLOB distinctions;
- transitioning a running table import to validating only when all batch
  ledger entries are committed and read/write totals match;
- marking a pending/running/validating import failed while preserving its
  last durable cursor and counters.

A failed run is not automatically resumed. The operator must inspect the
failure, correct the cause, and explicitly re-register the reviewed contract.
Validation completion remains gated by passed row-count, checksum, PK and FK
evidence. The structural validator intentionally leaves checksum inconclusive.
