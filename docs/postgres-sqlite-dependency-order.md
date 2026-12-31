# PostgreSQL SQLite dependency order

Migration `0016_sqlite_contract_dependency_order.sql` creates the
`runtime.sqlite_contract_dependency_order` view consumed by
`import_reviewed_database`.

Edges point from dependent tables to referenced tables. The view computes the
maximum reachable dependency depth, placing dependency-free tables first and
their dependents later. It marks tables participating in detected cycles;
the import runner excludes those rows.

This is metadata only. It does not approve contracts, create target DDL, start
imports, or modify SQLite data. Reviewed contracts, registered migration runs,
and applied target DDL remain mandatory.
