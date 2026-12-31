# SQLite to PostgreSQL SQL Compatibility Inventory

## Scope and status

This is a source-level inventory of ten high-impact backend modules on the
`master` branch. It is not a repository-wide SQL audit and does not claim
that every SQL statement has been classified. The inspected files are:

- `backend/src/database.rs`
- `backend/src/sqlite_writer.rs`
- `backend/src/main.rs`
- `backend/src/agent_execution.rs`
- `backend/src/runtime_manager.rs`
- `backend/src/knowledge_graph.rs`
- `backend/src/pipeline.rs`
- `backend/src/workspace.rs`
- `backend/src/navigation.rs`
- `backend/src/engineering_intelligence.rs`

The scan identifies migration blockers and ownership boundaries. Counts below
are source-token occurrence counts from these files, not counts of unique SQL
statements. In particular, the raw `?` character count is intentionally not
reported because Rust syntax and error propagation produce false positives.

## Findings

### 1. SQLite is a pervasive storage contract

The inspected files directly reference `SqlitePool` and/or
`SqliteConnection`. The heaviest coupling is in:

| Module | SqlitePool references | SqliteConnection references |
|---|---:|---:|
| agent_execution.rs | 89 | 34 |
| runtime_manager.rs | 37 | 1 |
| engineering_intelligence.rs | 30 | 10 |
| database.rs | 18 | 1 |
| sqlite_writer.rs | 18 | 2 |
| workspace.rs | 5 | 13 |
| main.rs | 3 | 0 |
| knowledge_graph.rs | 9 | 3 |
| navigation.rs | 9 | 3 |

These counts include imports, type signatures, and test code. They are not
query counts. A global pool-type replacement is therefore unsafe: it would
change public/internal interfaces without translating SQL semantics,
transaction behavior, or writer ownership.

### 2. SQLite-specific SQL and metadata access

The following constructs were observed:

- `PRAGMA table_info`, `PRAGMA table_xinfo`, `PRAGMA index_list`,
  `PRAGMA index_info`, and `PRAGMA wal_checkpoint`.
- `sqlite_master` and table-valued PRAGMA metadata queries.
- `INSERT OR IGNORE` across schema initialization, agent execution,
  knowledge graph, workspace, navigation, and the write queue.
- SQLite date/time functions including `strftime` and `julianday`.
- `last_insert_rowid()` in `sqlite_writer.rs`.

These are not all equivalent migration blockers:

| Construct | PostgreSQL migration treatment |
|---|---|
| PRAGMA schema inspection | Replace with `information_schema`, `pg_catalog`, or migration metadata queries. |
| PRAGMA WAL checkpoint | Remove from PG path; PostgreSQL has different WAL/checkpoint controls. |
| sqlite_master | Replace with `pg_catalog` / `information_schema`; preserve SQLite path only for source inventory/import. |
| INSERT OR IGNORE | Review conflict target and use `ON CONFLICT (...) DO NOTHING`; do not blindly translate where uniqueness semantics differ. |
| INSERT OR REPLACE | Review carefully. SQLite REPLACE may delete then insert, affecting foreign keys and triggers; PostgreSQL needs an explicit UPDATE/UPSERT design. |
| strftime / julianday | Convert to native timestamp arithmetic or explicit epoch expressions, preserving timezone and precision semantics. |
| last_insert_rowid | Use `INSERT ... RETURNING` and propagate the returned key. |
| `?` bind markers | SQLx PostgreSQL uses `$1`, `$2`, etc.; convert only SQL strings, not Rust question marks. |

### 3. Writer queue is a separate migration boundary

`SqliteWriteQueue` is referenced by the database layer and multiple domain
modules. `sqlite_writer.rs` also exposes SQLite-specific connection and result
behavior, including `last_insert_rowid()`.

The queue should not be mechanically retargeted to PostgreSQL. The migration
needs an explicit PostgreSQL writer implementation or a backend-neutral
command contract with backend-specific execution. Preserve serialization,
idempotency, transaction boundaries, cancellation, and result propagation.
The PostgreSQL outbox remains the durable boundary for Elasticsearch
projections; it does not replace the transactional writer for domain records.

### 4. Domain concentration

The most significant direct SQLite coupling in this sample is in
`agent_execution.rs`, followed by `engineering_intelligence.rs`,
`runtime_manager.rs`, and `workspace.rs`. These modules should be migrated
by bounded context and table ownership, not by file-wide textual replacement.

`pipeline.rs` has no direct `SqlitePool` or SQLite metadata references in
this scan. That is not proof that it is database-independent: it may call
database-backed services in other modules.

## Recommended migration order

1. **Define storage contracts and ownership.** Map each table to one of the
   PostgreSQL schemas (`user_domain`, `agent`, `runtime`, `evidence`,
   `knowledge`, `telemetry`). Record readers, writers, foreign keys, and
   transaction boundaries.
2. **Introduce PostgreSQL-native repositories for a small bounded context.**
   Use explicit `$n` bind markers, `RETURNING`, and schema-qualified names.
   Keep SQLite repositories operational during the transition.
3. **Migrate writer semantics.** Specify idempotency keys, conflict behavior,
   transaction atomicity, retry policy, and shutdown/drain behavior before
   switching any caller.
4. **Migrate domain modules incrementally.** Start with a low-coupling context,
   then agent/runtime paths. Avoid changing all modules in one commit.
5. **Add parity and migration validation.** Compare row counts, primary keys,
   foreign keys, nullability, timestamp interpretation, JSON payloads, and
   representative query results. Keep SQLite source files untouched until
   validation and rollback criteria are met.
6. **Move Elasticsearch projections behind the PostgreSQL outbox.** Verify
   replay safety and idempotent consumers before enabling asynchronous
   projection as the only path.

## Explicit non-goals

- This inventory does not claim PostgreSQL is already the system of record.
- It does not change runtime storage behavior.
- It does not implement a data importer.
- It does not claim PostgreSQL will reduce end-to-end chat latency.
- It does not establish a complete repository-wide compatibility count.

## Next audit pass

Continue through the remaining backend Rust modules and inspect SQL string
contents, not just type references. Produce a per-table read/write ownership
map and classify each SQL statement as portable, mechanically convertible,
or semantically SQLite-specific before implementing repository adapters.
