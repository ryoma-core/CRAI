# SQLite Migration Preflight

Migration `0012_sqlite_migration_preflight.sql` adds
`runtime.sqlite_migration_preflight`, a consolidated operator-facing view
joining source inventory, human ownership/import decisions, DDL review flags,
dependency-cycle signals, and any existing import run.

Possible states include:
- `blocked_ownership_missing`
- `blocked_ownership_unreviewed`
- `blocked_target_schema_missing`
- `blocked_import_mode_undecided`
- `blocked_ddl_review`
- `blocked_dependency_cycle_review`
- `blocked_source_schema_changed`
- `already_completed`
- `resume_or_execute`
- `policy_action_required`
- `reviewed_candidate`

`reviewed_candidate` is only a preflight outcome. It is not an automatic
authorization to execute generated DDL or import rows. Target table naming,
DDL review, typed conversion, and rollback plan remain explicit per-table
requirements.

Example:

```sql
SELECT source_database, source_table, target_schema, import_mode,
       ddl_review_status, has_dependency_cycle, preflight_status
FROM runtime.sqlite_migration_preflight
ORDER BY source_database, preflight_status, source_table;
```
