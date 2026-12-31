# PostgreSQL DDL Candidate Compiler

Migration `0013_sqlite_ddl_candidate_compiler.sql` adds
`runtime.render_sqlite_table_ddl_candidate(source_database, source_table,
target_schema, target_table)`.

The function is deliberately conservative:
- Requires a current source inventory and an explicit reviewed ownership decision.
- Accepts only `copy` or `rebuild` import policies.
- Requires the DDL readiness view to report no flagged type/generated/index issue.
- Blocks tables with dependency cycles.
- Uses PostgreSQL identifier quoting via `format('%I', ...)`.
- Emits candidate column types, nullability, and ordered primary-key columns.
- Does not emit defaults, foreign keys, indexes, generated expressions, triggers,
  or execute the returned SQL.

Example after inventory and human review:

```sql
SELECT runtime.render_sqlite_table_ddl_candidate(
  'user', 'conversations', 'user_domain', 'conversations'
);
```

The returned text must be reviewed before execution. SQLite INTEGER is mapped
to BIGINT as a candidate only; application range and generated-key behavior
still require validation. This is not yet a general importer or proof of
schema parity.
