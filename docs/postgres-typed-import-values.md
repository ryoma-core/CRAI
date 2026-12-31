# Typed SQLite Import Value Contract

The importer now has a lossless runtime cell representation in
`backend/src/postgres.rs`:

- NULL remains NULL.
- INTEGER remains signed 64-bit integer.
- REAL remains IEEE-754 binary64.
- TEXT remains UTF-8 text.
- BLOB remains raw bytes.

The decoder inspects SQLite's actual per-cell storage class rather than
assuming the declared column affinity determines the stored value. This is
important for SQLite NUMERIC-affinity columns, which can contain different
runtime storage classes.

`sqlite_rows_checksum` computes a deterministic SHA-256 over ordered rows
using explicit storage-class tags, row/cell counts, and length prefixes.
This prevents collisions caused by ambiguous concatenation and distinguishes
values such as integer 12 and text "12".

This is the typed source-reading/checksum foundation only. It does not yet
write PostgreSQL rows. The target writer must bind each enum variant using
typed SQLx binds, use stable PK ordering, and commit each data batch together
with its ledger checkpoint. Cross-database atomicity is not claimed.
