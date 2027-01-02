# PostgreSQL Storage Cutover Audit

> Status: **INCOMPLETE**. This document records source-level findings from the current `master` snapshot. It is not a claim that runtime behavior, data parity, Build, Test, or CI has been verified.

## Audit baseline

- Audited branch: `master`
- Baseline commits include `30d35064` (persistent Elasticsearch vector retrieval disabled), `93146123` (Knowledge Outbox confirmation error handling), and README architecture commits `083561c4` / `b8d7c306`.
- Scope of this pass: Backend PostgreSQL initialization, shared application state, Asset, Navigation, and database initialization.
- No database was modified. No migration, purge, Build, Test, or CI command was run.

## Confirmed blockers

### 1. PostgreSQL is still optional at startup

`backend/src/postgres.rs` (`connect_and_migrate_from_env`) returns `Ok(None)` when `CRAI_POSTGRES_URL` is absent and logs that SQLite remains active. `backend/src/main.rs` stores `postgres` as `Option<PostgresPools>`.

`backend/src/main.rs` initializes split SQLite databases via `database::initialize_split(...)` even when PostgreSQL is configured. It also starts `SqliteWriteQueue` instances for user and agent databases. Therefore PostgreSQL is not yet the only persistent domain authority.

### 2. Domain routing is controlled by independent feature flags

`backend/src/main.rs` still reads `CRAI_POSTGRES_USER_READS`, `CRAI_POSTGRES_USER_WRITES`, `CRAI_POSTGRES_AGENT_WRITES`, `CRAI_POSTGRES_EVIDENCE_WRITES`, and `CRAI_POSTGRES_KNOWLEDGE_WRITES`.

User writes require User reads, but the remaining flags still permit mixed per-domain routing. This is a staged migration model, not the target single-authority model in the Architecture Constitution.

### 3. Asset still contains SQLite production fallback paths

`backend/src/asset.rs` contains many `postgres_asset_enabled()` branches with direct `state.agent_db` reads and `state.agent_writer` writes in the alternate branch. It also retains `SqliteConnection`-typed helpers. The presence of PostgreSQL SQL in a handler does not prove the handler is PostgreSQL-only.

### 4. Navigation still contains SQLite-backed retrieval and catalog paths

`backend/src/navigation.rs` uses `postgres_navigation_enabled()` and other PostgreSQL feature gates. Several paths still read `state.agent_db`; the module also retains SQLite pool initialization, connection-typed helpers, and SQLite writer-based operations.

### 5. Shared state and database infrastructure remain SQLite-coupled

`backend/src/main.rs` `AppState` still owns `user_db`, `agent_db`, `user_writer`, and `agent_writer` alongside optional PostgreSQL pools.

`backend/src/database.rs` remains a large SQLite schema initialization and legacy import module. It includes SQLite pool creation, schema initialization, and SQLite-specific worker/test helpers. It cannot be removed until all production callers and recovery workflows have been migrated and verified.

`backend/Cargo.toml` still enables SQLx `sqlite` and includes `rusqlite`. These dependencies may remain temporarily for explicitly isolated legacy import tooling or tests, but must not remain as production domain storage after cutover.

## Implementation progress (2027-01-02)

The following PostgreSQL Asset mutation paths now write their domain row and enqueue the corresponding Asset outbox event in the **same PostgreSQL transaction**:

- Asset Project creation: `asset_projects` + `asset.project.created`.
- Asset Project target-project relink/unlink: `asset_projects.target_project_id` + `asset.project.target_updated`.
- Pairing-code creation: `asset_pairing_codes` + `asset.agent.pairing_code.created`.
- Agent directory-registration commands: `asset_agent_commands` + `asset.agent_command.created`.
- Game-project directory-registration commands: `asset_agent_commands` + `asset.agent_command.created`.

Implementation commits:
- `246bb611b72f1539732d0e7fd3946142329666e0`
- `79146c9ec043d6d9e839668d376a184277e85f0b`

These changes improve PostgreSQL transaction/outbox consistency only when the existing PostgreSQL feature gate is enabled. They **do not** complete the Asset cutover: SQLite branches remain, the PostgreSQL feature gate remains, and the full Agent/Asset worker/lease/recovery surface has not been migrated. Build, tests, database integration tests, and CI are not yet verified for these commits.

### 6. Agent permission and audit workflows are PostgreSQL-only

The Agent Control permission-grant lifecycle now fails closed when PostgreSQL is not configured instead of falling back to SQLite:

- Grant listing reads only `agent.project_permission_grants`.
- Grant creation and revocation mutate PostgreSQL and append the project audit/cross-system ledger records in the same PostgreSQL transaction.
- Permission checks and one-time grant consumption use PostgreSQL row locking and transaction-scoped audit/ledger writes.
- Project execution audit listing reads only `runtime.project_execution_audit`.

Implementation commit: `feacf8080b0aefd91083b0c6ebc3d1b89a9081e2`.

This is a bounded workflow cutover, not a full Agent cutover. Other Agent Control routes/helpers and the broader application still retain SQLite paths; PostgreSQL startup is still optional. No Build, tests, or CI result is claimed for this change.

### 7. Project audit append path is PostgreSQL-only

The shared `record_event_as` path no longer reads the SQLite audit head or submits audit writes to the SQLite writer queue. It now:

- Requires the PostgreSQL runtime pool and fails closed with HTTP 503 when it is unavailable.
- Appends through `postgres_integrity::append_project_audit`, preserving the PostgreSQL project-scoped advisory lock and hash-chain contract.
- Commits the audit append in an explicit PostgreSQL transaction.

Implementation commit: `8999cb614d81783b84218f1e52bd8d58fcb5d8b4`.

This removes one shared production SQLite audit-write route. The legacy SQLite statement builder and other Agent Control SQLite helpers remain and require separate caller-by-caller migration. Build, tests, and CI are not yet verified.

### 8. Global system permission lifecycle moved to PostgreSQL

PostgreSQL migration `0077_system_permission_postgres.sql` adds the `agent.system_permission_grants` and `agent.system_permission_audit` tables. Migration `0078_system_permission_audit_immutability.sql` adds database-enforced rejection of UPDATE, DELETE, and TRUNCATE on the audit ledger. Startup foundation verification now requires migration version 78 and both tables.

The Agent Control system permission endpoints and enforcement path now use PostgreSQL only:

- Grant creation and revocation update the PostgreSQL grant table.
- Grant listing and audit listing read the PostgreSQL tables.
- `require_system_permission` locks the selected active grant row and appends the usage audit event.
- Grant mutation/consumption, hash-chained audit append, and Agent Outbox enqueue occur in the same PostgreSQL transaction.
- The system audit hash chain is serialized with a transaction-scoped advisory lock.
- Missing PostgreSQL returns HTTP 503; there is no runtime SQLite fallback in these handlers.

Implementation commits:
- `94b8ccbe8c8552f8e165f9700891251343ce8c80` (schema)
- `50748efda0772be3a6d1fc4228ed00c7cda9f5e0` and `3869e6d0bdaefdb7274c0eb08587d3817d6eca7e` (startup schema gate, migration version 78)
- `9b27912266ed2cfe80de6c879c214b8458c6b2a4`, `78bce304d62902ac81a4604f06447341aa9edc7b`, `3e085848e86543a406ba6c1bee26ac5f99ad3d87`, `97e7d057f1d8457ddb72a3940edef1203f72f7ca`, and `ec8d8c3f2a10f6fa54c61df30345417553ae72f4` (Agent Control implementation, transactional project-grant Outbox, and formatting)

The global system permission audit is database-enforced append-only: UPDATE, DELETE, and TRUNCATE are rejected by migration 0078.

Project-scoped permission grants were also tightened: create, revoke, and one-time consume now enqueue their Agent domain outbox events in the same transaction as the grant mutation and integrity-ledger writes. Non-one-time grant checks do not emit a misleading `consumed` event.

The SQLite transaction helpers remain for legacy writer compatibility and are not evidence that the wider Agent domain is cut over. The migration has not been applied to the user's local database in this session. Build, tests, and CI remain unverified.

### 9. Asset Project and Job read paths are PostgreSQL-only

Asset Project, Agent enrollment, command-registration, and conversation workflows have additional PostgreSQL-only coverage:

- Asset Project create, list, and target-project update use PostgreSQL. Project creation and target relinking/unlinking enqueue Asset Outbox events in the same transaction.
- Pairing-code creation and Agent enrollment use PostgreSQL. Enrollment locks and consumes the pairing code, creates the Agent record, and enqueues the enrollment event in one transaction.
- Directory and Game Project directory-registration commands use PostgreSQL and enqueue command-created events atomically.
- Agent enrollment consumes the pairing code and creates the Agent row atomically with its enrollment Outbox event.
- Agent authentication for artifact uploads uses a PostgreSQL row lock and updates online/last-seen state. An online status transition emits an Asset Outbox event in the same transaction.
- Agent command claim/completion now use PostgreSQL only. Claims use row locking with `SKIP LOCKED`, claim epochs, and Outbox events; expired claims are requeued with explicit expiry events. Completion validates the current claim epoch and commits directory metadata, command result, and completion event together. Promotion completion remains explicitly blocked pending cross-domain transaction support.
- Artifact upload validates the running job against PostgreSQL, publishes immutable bytes to Local Storage, then commits artifact metadata and its Outbox event atomically in PostgreSQL. The previous blob is removed only after commit; a failed metadata transaction removes the newly published file unless the commit response is ambiguous, in which case PostgreSQL metadata is reconciled before any cleanup.
- Asset Job listing reads jobs, artifact metadata, and promotion metadata from PostgreSQL, after a PostgreSQL-backed project permission check.
- Asset conversation listing and artifact download metadata lookup use PostgreSQL. Artifact bytes continue to be read from Local Storage using the stored path, preserving the storage architecture.
- Asset conversation message creation writes the message and its Asset Outbox event in the same PostgreSQL transaction, after checking the target project permission and optional job ownership.

Implementation commits:
- `6334d19a2fd6609c848303026dab3bfe18873b70` (Asset Project listing)
- `966cf5437a04288c08d6b6cd90ce358be4bf9a4c` (Asset Project create/update and pairing-code creation made PostgreSQL-only)
- `c4081c36c68944e6494254efdc6a11309b27c31e` (Agent enrollment made PostgreSQL-only with transactional Outbox)
- `4e89b86b942ad6992b6a0359f90649b33f246c8d` (directory-registration commands made PostgreSQL-only)
- `c1d093c5884c9d30383f7f9a11e37ed74352fe57` (PostgreSQL Agent authentication and transactional artifact upload)
- `a8459e7b5346d98e74dee8fdf76a01c84f1c4043` (reconcile ambiguous artifact metadata commits before file cleanup)
- `84daca0d266e483ff004188c68632de8217bfe49` (PostgreSQL Agent command claim/completion and transactional Outbox)
- `6915f46248ffe0eac65f6042de367b574cc6e8cd` (Asset Job, artifact, and promotion listing)
- `9450bcdd1d24e5d3a0416bd239d3da013f81858e` (Asset conversation and artifact reads)
- `d71a093e0187d9442aa34d497f3ee158de4300be` (Asset conversation message write + Outbox)

These are bounded workflow slices only. Agent authentication/heartbeat, command claim/completion, artifact upload, job execution/lease, promotion, cancellation, and recovery still require their own PostgreSQL cutover and transaction/outbox review. Build, tests, and CI are not yet verified.

## Required migration sequence

1. **Inventory and classify:** enumerate every production SQLite open/read/write, writer queue, schema initializer, background worker, and route. Mark each as domain persistence, immutable artifact/file access, legacy import-only, or test-only.
2. **Agent and Asset:** migrate every route, worker, permission check, lease, artifact metadata operation, and recovery path to PostgreSQL transactions. Remove runtime SQLite branches only after parity tests cover the complete workflows.
3. **Knowledge and Navigation:** make PostgreSQL the sole source for source/version/artifact metadata, Navigation terms/catalog, BM25 candidate lookup, and Knowledge lifecycle state. Keep Generation files and immutable HNSW artifacts in Local Storage.
4. **User, Evidence, Runtime, Telemetry:** complete the remaining PostgreSQL read/write paths and transaction boundaries. Remove per-domain routing flags after all domains are cut over.
5. **Outbox and Recovery:** verify same-transaction domain mutation + outbox enqueue, idempotent consumers, lease fencing, retry, replay, and crash recovery across domains.
6. **Startup simplification:** make PostgreSQL required and fail-closed; remove SQLite domain pool initialization and writer queues from production `AppState`. Retain a separately invoked, offline, explicit legacy importer only if still required.
7. **Dependency and schema cleanup:** remove production SQLite dependencies, schema initializers, fallback SQL, and obsolete environment variables. Keep test-only SQLite only where a test explicitly validates the legacy importer.
8. **Cutover proof:** validate row counts, checksums, foreign-key/reference integrity, event delivery parity, and recovery behavior before any legacy database is archived or deleted. Define and rehearse rollback without silently restoring dual-write operation.

## Acceptance gates

- No production code path opens or writes a SQLite domain database.
- No runtime flag selects between PostgreSQL and SQLite for a domain.
- Every domain read/write path and background worker uses PostgreSQL with explicit transaction semantics.
- PostgreSQL unavailability fails closed and is surfaced in health/readiness.
- Local Knowledge Generation and HNSW artifacts remain local and immutable; PostgreSQL stores their metadata and references.
- Elasticsearch is used only for execution-scoped retrieval workspace data; no persistent domain or Knowledge ANN index is created.
- Outbox consumers are idempotent and recoverable after process termination.
- Full Build, unit/integration tests, and CI pass. Until run, these gates remain unverified.

## Next implementation target

Start with **Agent/Asset**, because both share the `agent` PostgreSQL pool/schema but currently expose extensive SQLite fallback paths. Migrate one complete workflow at a time, including reads, writes, workers, permissions, and recovery. Do not flip the global startup switch until all production domains are migrated.
