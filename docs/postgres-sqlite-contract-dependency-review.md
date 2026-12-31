# SQLite Contract Dependency and DDL Review

Migration `0008_sqlite_contract_dependency_review.sql` adds four analysis
surfaces. They consume the captured SQLite catalog and do not alter source
SQLite databases or create PostgreSQL application tables.

## Composite foreign keys

`runtime.sqlite_contract_foreign_key_groups` groups rows by source database,
table, and SQLite foreign-key id. The `column_pairs` JSON array preserves
SQLite's `seq` order, so a composite relationship is not mistaken for
several independent constraints.

## Dependency cycles

`runtime.sqlite_contract_dependency_cycles` walks the directed graph where
each dependent table references a dependency table. It reports paths that
return to an already visited table. The traversal is bounded to 256 path
entries to prevent unbounded expansion on pathological catalogs.

Cycle results are review signals, not an import order. Acyclic dependencies
still require topological ordering, and cross-schema references require
ownership approval.

## DDL review flags

`runtime.sqlite_contract_ddl_readiness` flags:
- hidden/generated columns,
- NUMERIC and undeclared type affinity cases,
- partial indexes,
- expression or unresolved index columns,
- foreign-key group count.

The status is deliberately conservative. Even a row without these flags is
labelled `structural_review_required`; this is not an automatic approval for
DDL generation. The source schema does not capture every semantic detail
needed for a safe conversion, including all expression/collation semantics
and application-level value encoding.

## Suggested queries

```sql
SELECT * FROM runtime.sqlite_contract_foreign_key_groups
ORDER BY source_database, table_name, constraint_id;

SELECT * FROM runtime.sqlite_contract_dependency_cycles
ORDER BY source_database, start_table;

SELECT * FROM runtime.sqlite_contract_ddl_readiness
ORDER BY source_database, table_name;
```

No data importer, runtime storage switch, or PostgreSQL target DDL is
introduced by this migration.
