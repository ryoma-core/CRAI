# PostgreSQL DDL Planning from SQLite Contracts

Migration `0009_sqlite_contract_ddl_planning.sql` extends the contract
catalog. It does not execute generated DDL or migrate application rows.

## Index contract completeness

The SQLite inventory now uses `PRAGMA index_xinfo` and captures:
- key and auxiliary index columns,
- expression/unresolved column markers,
- sort direction,
- collation,
- key-column marker,
- original `sqlite_master.sql` index definition.

The exact index SQL is retained because index metadata alone cannot recreate
partial predicates, expression syntax, or all collation semantics.

## Type mapping candidates

`runtime.sqlite_contract_type_mapping` applies SQLite declared-type affinity
precedence and exposes conservative PostgreSQL candidates:
- INTEGER -> BIGINT
- TEXT -> TEXT
- BLOB -> BYTEA
- REAL -> DOUBLE PRECISION
- NUMERIC -> no automatic candidate

These are candidates, not final schema decisions. SQLite's dynamic typing
means affinity does not prove the range or actual value domain. Boolean,
date/time, decimal, JSON, and identifier semantics require application/data
review. Hidden/generated columns are separately flagged.

## Defaults

`runtime.sqlite_contract_default_review` retains the source default exactly
and classifies it for review. It does not translate SQLite functions or
assume that a textual expression has equivalent PostgreSQL semantics.

## Dependency order and cycles

`runtime.sqlite_contract_dependency_order` calculates a longest dependency
depth for each table. On an acyclic graph, ascending depth places referenced
tables before dependents. Tables participating in a detected cycle have
`has_cycle=true` and no creation order. They require a staged plan, such as
creating tables first and adding constraints afterward, after ownership
review. This view is a planning aid, not a substitute for checking composite
and cross-schema constraints.

## Candidate column fragments

`runtime.sqlite_contract_column_plan` exposes quoted, candidate column
fragments only when a conservative type candidate exists. It intentionally
does not append NOT NULL, DEFAULT, PK, UNIQUE, or FK clauses. Those clauses
need separate semantic review and constraint ordering.

## Queries

```sql
SELECT * FROM runtime.sqlite_contract_type_mapping
ORDER BY source_database, table_name, column_name;

SELECT * FROM runtime.sqlite_contract_default_review
WHERE default_review_status <> 'no_default'
ORDER BY source_database, table_name, column_name;

SELECT * FROM runtime.sqlite_contract_dependency_order
ORDER BY source_database, has_cycle, creation_order NULLS LAST, table_name;

SELECT * FROM runtime.sqlite_contract_column_plan
ORDER BY source_database, table_name, column_name;

SELECT source_database, table_name, index_name, index_definition, indexed_columns
FROM runtime.sqlite_contract_indexes
ORDER BY source_database, table_name, index_name;
```

No importer, runtime storage switch, or automatic PostgreSQL DDL execution is
introduced. Human ownership and import-policy review remains mandatory.
