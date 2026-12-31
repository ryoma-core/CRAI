# PostgreSQL Migration Plan

## Decision

PostgreSQL becomes CRAI's transactional system of record. Elasticsearch remains the search and retrieval projection engine. SQLite is retained during migration and is not removed until parity, data-integrity, and rollback checks pass.

## Current repository baseline

- Backend SQL access is implemented with SQLx 0.8 and SQLite.
- The current database layer initializes separate User and Agent SQLite pools.
- User data includes conversations, messages, attachments, query executions, retrieval runs, channel hits, and retrieval fallbacks.
- Agent data includes Asset Agent/Project/Job state and project/agent execution orchestration tables.
- The backend has SQLite-specific writer queues, PRAGMA-based schema inspection/migrations, and SQL statements using SQLite dialect features.
- RuntimeManager has SQLite-specific persistence paths that must be reviewed individually rather than mechanically rewritten.
- Elasticsearch is already used for search and Cognitive Workspace responsibilities and remains in place.

## Target topology

One local PostgreSQL cluster and one PostgreSQL database initially, with separate schemas and connection pools by bounded context: user, agent, runtime, evidence, knowledge, telemetry.

Elasticsearch remains responsible for BM25, vector/HNSW, hybrid retrieval, and search-oriented Cognitive Workspace projections. Original documents and large artifacts remain on the filesystem.

Do not create one PostgreSQL server per domain by default. Split schemas, roles, and pools first; introduce separate databases or instances only when measured isolation or scaling requirements justify them.

## Migration invariants

1. No SQLite database or data file is deleted during migration.
2. PostgreSQL schema changes are versioned and applied through SQLx migrations.
3. All data copy operations are repeatable and idempotent.
4. Primary keys and logical IDs are preserved.
5. Foreign-key relationships and uniqueness constraints are validated after copy.
6. The application must not silently dual-write without a durable reconciliation mechanism.
7. Elasticsearch is a projection, not the source of truth for transactional records.
8. Outbox records and their source mutation are committed in the same PostgreSQL transaction.
9. Cutover is gated on row counts, orphan checks, checksums for JSON/text payloads, and end-to-end tests.
10. Rollback keeps the original SQLite files intact and records the cutover boundary.

## Work packages

### PG-0: Inventory and compatibility audit

- Enumerate every SQLite table, index, trigger, and migration version in both databases.
- Find all SQLx SQLite pool types, direct SQLx query calls, rusqlite usage, writer queue callers, and RuntimeManager persistence paths.
- Classify dialect dependencies: PRAGMA, INSERT OR IGNORE, AUTOINCREMENT, last_insert_rowid, SQLite date/time functions, conflict handling, and dynamic SQL.
- Identify cross-database workflows and their current lock/compensation behavior.
- Record current table counts and representative query latency before migration.

### PG-1: PostgreSQL foundation

- Add SQLx PostgreSQL support and a PostgreSQL connection configuration.
- Add startup connectivity and schema-version checks.
- Add SQLx migration files with explicit schemas, constraints, and indexes.
- Add separate pools for bounded contexts and pool telemetry.
- Keep SQLite as the active backend until the next work package is ready.

### PG-2: Repository and query portability

- Introduce repository interfaces around domain operations, not a generic SQL string adapter.
- Port User and Agent repositories in bounded, testable groups.
- Replace SQLite writer queues with PostgreSQL-native async transactions and bounded admission where needed.
- Preserve transactional lease fencing, idempotency, and state-transition semantics.
- Remove SQLite-only SQL from migrated code paths.

### PG-3: Data migration

- Implement a read-only SQLite export and repeatable PostgreSQL importer.
- Preserve IDs, timestamps, JSON payloads, and relationships.
- Validate row counts, key uniqueness, foreign keys, and payload checksums.
- Support dry-run and resumable batches.
- Never mutate or delete the source SQLite databases.

### PG-4: Runtime and cross-domain workflows

- Port RuntimeManager leases/admission and Agent execution state.
- Replace cross-SQLite coordination with explicit PostgreSQL transactions.
- Review transaction isolation and lock ordering for high-contention workflows.
- Add concurrency tests for lease fencing, duplicate dispatch, idempotency, and starvation.

### PG-5: Elasticsearch projection consistency

- Add a transactional outbox in PostgreSQL for records that need ES projection.
- Make projection consumers idempotent and retryable.
- Track projection version/checkpoint and dead-letter failures.
- Reconcile PostgreSQL source records against ES documents.
- Keep retrieval queries in Elasticsearch; do not move them into the transactional repository.

### PG-6: Cutover and SQLite retirement

- Run shadow reads and compare results.
- Run migration and integrity validation against a backup.
- Switch reads/writes behind an explicit backend configuration.
- Observe production-like workloads and compare latency/error metrics.
- Keep a documented rollback procedure.
- Remove SQLite runtime dependencies and files only in a separate final change after explicit validation.

## Acceptance criteria

- Windows CI format, check, tests, and release build pass.
- PostgreSQL migration tests pass on a clean database and on an upgraded database.
- Import can be rerun without duplicates or data loss.
- All required foreign keys and uniqueness constraints validate.
- Runtime lease and Agent dispatch concurrency tests pass.
- No migrated production path uses SQLite writer queues or SQLite-only SQL.
- Elasticsearch projection lag, retry, and reconciliation are observable.
- Query latency and end-to-end chat stage timings are measured separately; database migration is not considered a chat-latency success unless measured DB wait is reduced.

## First implementation boundary

The first code change should establish PostgreSQL connectivity and versioned migrations without changing the active SQLite runtime path. The next change should port one bounded context at a time. This avoids an untestable all-at-once database rewrite.