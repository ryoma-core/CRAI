# SQLite Table Contract Extraction

## Purpose

The PostgreSQL catalog now exposes normalized, queryable projections of the
captured SQLite schema. These are extracted facts, not approved PostgreSQL DDL.

## Read-only contract views

- `runtime.sqlite_contract_columns`: declared type, SQLite affinity,
  nullability, default, primary-key order, and hidden/generated-column marker.
- `runtime.sqlite_contract_foreign_keys`: source/target columns and
  ON UPDATE / ON DELETE / MATCH behavior.
- `runtime.sqlite_contract_indexes`: uniqueness, origin, partial-index flag,
  and indexed-column metadata.
- `runtime.sqlite_contract_dependencies`: directed table dependency edges.

SQLite affinity is calculated using SQLite's declared-type affinity rules.
It is not a lossless PostgreSQL type mapping. In particular, NUMERIC affinity,
dynamic typing, generated columns, expression indexes, collations, and
application-level serialization require review before DDL generation.

## Human review gate

`runtime.sqlite_table_contract_reviews` stores decisions separately from
captured facts. Extraction does not auto-assign ownership or import policy.

- `ownership_status=pending` is the default.
- `owner_schema` must be one of the six CRAI bounded-context schemas.
- `import_mode` remains `undecided` until an explicit decision:
  `copy`, `rebuild`, `exclude`, or `provenance_only`.
- `reviewed` is a human decision, not an inference from table names.

## Initial inspection queries

```sql
SELECT source_database, table_name, column_name, declared_type,
       sqlite_affinity, not_null, default_value, primary_key_order, hidden
FROM runtime.sqlite_contract_columns
ORDER BY source_database, table_name, primary_key_order DESC, column_name;

SELECT *
FROM runtime.sqlite_contract_foreign_keys
ORDER BY source_database, table_name, constraint_id, sequence;

SELECT source_database, table_name, index_name, is_unique, is_partial,
       indexed_columns
FROM runtime.sqlite_contract_indexes
ORDER BY source_database, table_name, index_name;

SELECT source_database, dependent_table, dependency_table, on_delete, on_update
FROM runtime.sqlite_contract_dependencies
ORDER BY source_database, dependent_table, dependency_table;

SELECT source_database, table_name, owner_schema, ownership_status, import_mode
FROM runtime.sqlite_table_contract_reviews
ORDER BY source_database, table_name;
```

## Safety and freshness

The inventory is committed per source database as one PostgreSQL transaction.
Stale table/view/trigger entries are pruned only after the full source scan
succeeds. The cleanup predicate treats legacy rows with a NULL generation as
stale during the first completed generation.

These views do not yet calculate dependency cycles or generate target DDL.
Those steps require explicit handling of composite foreign keys, generated
columns, expression/partial indexes, collations, triggers, and cross-schema
ownership decisions. No source data is imported and SQLite remains active.
