# Import Table Structural Validation

`validate_import_table_structure` performs real source/target table row-count
comparison and checks that the PostgreSQL target exposes one primary-key
constraint and the expected number of foreign-key constraints.

It writes immutable validation evidence for row count, PK, FK and checksum.
The checksum result is deliberately recorded as inconclusive because this
function does not yet read target values into the canonical SQLite cell format.
Consequently `complete_table_import` must refuse completion until a separate
value-level checksum validation has passed.

The FK check compares constraint counts only. It does not prove that each
SQLite FK maps to the correct PostgreSQL columns/actions, nor that existing
rows satisfy every relationship. DDL review and referential-integrity checks
remain mandatory.
