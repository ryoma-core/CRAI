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

### 3. Asset HTTP route migration is advanced; SQLite infrastructure residue remains

The current Asset HTTP route implementation no longer references `state.agent_db` or `state.agent_writer`, and the per-domain `postgres_asset_enabled()` selector has been removed. Project, Agent, Command, Artifact, and major Job lifecycle routes now use PostgreSQL. However, SQLite transaction helpers, test compatibility, and production AppState/database initialization remain and need a complete call-graph audit before global SQLite removal. Asset background workers and all recovery paths still require independent verification.

### 4. Navigation HTTP and catalog runtime paths are PostgreSQL-authoritative

The Navigation runtime has been cut over at the HTTP and Knowledge catalog synchronization boundaries:

- Navigation Search no longer reads `state.agent_db`, `state.user_db`, or uses the SQLite writer queues. The adapter branches now query PostgreSQL Agent, User, and Evidence schemas.
- Navigation Resolve has had the duplicate legacy SQLite resolver removed. Project, Agent Run, Cognitive Memory, Knowledge Item/Chunk, Workspace, Asset, and Conversation resolution use their PostgreSQL owner pools.
- Knowledge Chunk candidate retrieval and bounded chunk loading resolve metadata through PostgreSQL Navigation catalog records; chunk payloads remain in immutable Local Storage Generation artifacts.
- Navigation traces, execution links, and source locator projections are persisted by the PostgreSQL transaction helper.
- Working Memory retrieval evidence is stored through the PostgreSQL repository, and Cold Archive search uses its PostgreSQL repository.
- Navigation status reads PostgreSQL trace/catalog/index state.
- Main startup no longer initializes the SQLite Navigation schema for production. Knowledge Generation activation, reuse, and manual Navigation catalog synchronization call `pg_synchronize_knowledge_navigation_catalog` directly.
- Navigation module references to AppState SQLite pools/writers and per-domain PostgreSQL feature flags are now zero.

The module still contains SQLite pool/connection helpers and fixtures used by legacy SQLite-focused unit tests. These are not reached by the PostgreSQL-only Navigation HTTP paths. They require a separate test-only/legacy importer cleanup pass; this is not a claim that all SQLite dependencies have been removed from the Backend.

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

### 9. Asset Project, Agent, and Job lifecycle PostgreSQL route cutover

The Asset HTTP workflows have been extended beyond the initial read-path migration:

- Asset Project create/list/target relink and unlink use PostgreSQL. Mutations enqueue Asset Outbox events in the same transaction.
- Pairing-code creation, Agent enrollment, authentication, heartbeat, revocation, and directory-registration commands use PostgreSQL. Enrollment consumes the pairing code and creates the Agent row atomically.
- Agent command claim/completion use PostgreSQL row locks, `SKIP LOCKED`, claim epochs, expiry recovery, and transactional Outbox. Promotion command completion now updates the promotion state and appends the Game Project audit/cross-system ledger records in the same transaction; it is no longer intentionally blocked.
- Asset Job create/revision, list, approval, priority, claim, lease renewal, result acceptance, QA rework, cancellation, and cancellation-status reads use PostgreSQL.
- Job claim serializes global admission with a transaction-scoped advisory lock, checks recent PostgreSQL engineering resource diagnoses, requeues expired leases, and emits Outbox events for lease recovery and claim.
- Job creation/revision/approval/priority/cancellation/result transitions append relevant project audit and cross-system events where a linked Game Project exists, and enqueue domain Outbox events in the same PostgreSQL transaction.
- Artifact upload and Vision QA report persistence store metadata in PostgreSQL while bytes remain in Local Storage. Upload metadata commit ambiguity is reconciled before deleting a possibly live file.
- Promotion request/retry/completion uses PostgreSQL and records the cross-domain Game Project audit and ledger events.
- Asset Research authorization, job create/list/detail/claim review/retry/cancel, Design Brief edit/approval, and production handoff use PostgreSQL-only routes. Research worker start/completion/failure/cancellation and startup crash recovery enqueue Asset Outbox events transactionally; legacy SQLite Research implementation helpers are test-only.

Implementation commits for this wave:
- `8eccacbe24e382daa054a13fdba3c37c59e2362e` (Agent heartbeat, Job lease renewal, Job claim and lease recovery)
- `67dc47562cbdd2cbb9150ac3d52a30d563802560` and `ce1171cfceab72d6f282d98f77517a49f9169372` (PostgreSQL-only Job creation)
- `a0611279dead527f7b04b4fe3a5bcde001fd9fce` and `90bca05e7ec33e96a5395f0bbe7079ef9c5dd3e4` (PostgreSQL-only revision creation and SQLite fallback removal)
- `4c8043b2d0acdb8029eab22c54b8e8fd2992bfbc` (Job approval and priority transitions with audit/Outbox)
- `e9b5348b315a79a5db4df5609ff61171657d97e1` (Job cancellation with project audit, cross-system ledger, and Outbox)
- `9a86f99488115598603b60ceb986e8aa220643fc` (PostgreSQL cancellation status and Agent revocation)
- `8441e3f1febdb1a751b97ef52d0a23f2212c0805`, `a7f52b9a8c3a820860df662ba975c5cf88336222`, and `3d74f100a7f40b98fb5021e8998edf68653b7c37` (PostgreSQL Vision QA persistence and Job result/rework)
- `03ed2e5bf58c2c7d4ada39da939dd633e77410ea` and `e19720684f2e403fb0cde8a17da7be475585cc76` (PostgreSQL promotion request and completion)
- `f96b5706ec7e9849aab06aad2aa4c95414cd1f9d` (Job creation project audit and cross-system event)
- `66d072499da5832e90af5e479f04e434c97ad947` (removed obsolete Asset SQLite route-selection helpers)
- `8e2a6b3e7df61dcb54e836a56ba54ee262a7fe22` and `825cd39b61ed2d725c33c4f5551aa48464ab5f44` (active lease/admission indexes and startup schema gate version 79)

The current `backend/src/asset.rs` HTTP route implementation contains no direct `state.agent_db` or `state.agent_writer` references and no per-domain SQLite/PostgreSQL feature gate. Legacy SQLite transaction helper functions and writer-side compatibility code still exist and require a separate reference audit before they can be removed. This is not proof that all production Asset background-worker paths have been eliminated.

The migration has not been applied to the user's local PostgreSQL database in this session. Build, tests, and CI are not verified; these changes must not be treated as a completed cutover until the full verification gates pass.

### 10. Chat QueryExecution, RetrievalRun, and Working Memory lifecycle are PostgreSQL-authoritative

The Chat execution lifecycle now uses PostgreSQL Evidence persistence without consulting `CRAI_POSTGRES_EVIDENCE_WRITES`:

- QueryExecution creation uses `pg_create_query_execution` and receives the monotonic fencing token.
- QueryExecution heartbeat guard uses the PostgreSQL guard implementation.
- RetrievalRun and channel/fallback detail persistence use `pg_persist_retrieval_run`.
- Retrieval follow-up metadata, generation/review completion timestamps, and QueryExecution completion no longer use the SQLite writer fallback.
- Working Memory retrieval evidence is stored through the PostgreSQL repository, and completed Chat execution cleanup deletes from the PostgreSQL User repository.
- Chat archive fallback uses `cold_archive::search_archives_postgres`.
- The Chat handler no longer references `state.user_db` or `state.user_writer`, and contains no Evidence/User PostgreSQL feature-flag selection.

Evidence QueryExecution creation, RetrievalRun completion, QueryExecution answer, and QueryExecution failure now enqueue Evidence-domain Outbox events in the same PostgreSQL transaction as their state changes. The Outbox dispatcher has an Evidence confirmation consumer with schema/payload validation, lease claim, ACK/NACK, retry, and dead-letter sweep. RetrievalRun follow-up metadata updates and QueryExecution/ RetrievalRun message-link mutations also enqueue Evidence Outbox events transactionally.

The Working Memory cleanup worker and Cold Archive maintenance worker are now started against PostgreSQL directly. Main startup no longer initializes the SQLite Working Memory schema for production.

This is a bounded Chat and worker cutover, not a claim that every User/Evidence endpoint, worker, or repository is PostgreSQL-only. The Chat handler still contains Agent SQLite-backed task/project context paths that are part of the remaining Agent/Studio workflow migration.

### 11. Studio Workflow context and DAG dispatch lifecycle use PostgreSQL

- Chat project metadata, Studio task/scan context, next_step, and Chat task work-package construction use PostgreSQL repositories.
- Chat validates DAG dispatch identity from agent.agent_task_dispatches and extends the pre-run lease in PostgreSQL.
- claim_ready_tasks_postgres performs scheduler activation, expired-lease handling, global single-flight admission, task status transition, dispatch insert, and agent_task.dispatched Outbox insertion in one PostgreSQL transaction.
- Global admission is serialized with a transaction-scoped PostgreSQL advisory lock shared by normal claims and recovery claims.
- Scheduler status and stop APIs use agent.project_dag_schedulers; stop and automatic idle deactivation append Outbox events in the same PostgreSQL transaction.
- The persistent DAG worker scans enabled schedulers from PostgreSQL, performs stale Agent Run recovery through pg_recover_stale_agent_runs, dispatches ready tasks through the PostgreSQL claim path, and claims failed dispatches for checkpointed resume using a fresh fenced lease.
- Dispatch heartbeat renewal, initial dispatch failure, and recovery failure are PostgreSQL operations guarded by lease owner and epoch.
- Agent Run role-state persistence now writes PostgreSQL for both task-scoped fenced role checkpoints and non-task role states; the runtime feature-flagged SQLite fallback was removed from these write paths.
- Same-run Agent role-state context now reads the PostgreSQL role-state repositories, including task-scoped checkpoints and shared task workspace context. Execution-stage updates and stage-budget lookups are PostgreSQL-only.
- Agent project semantic scan selection, symbol search, architecture inspection, and symbol-impact analysis now read PostgreSQL workspace scan and JSONB semantic-file repositories without SQLite fallback.
- Native runtime telemetry ingestion and history now use PostgreSQL Telemetry tables; SQLite telemetry schema initialization is test-only and removed from backend startup.
- Cross-process Runtime admission now fails closed unless the PostgreSQL distributed admission store is configured; production SQLite admission fallback is test-only. Runtime status reports PostgreSQL admission availability rather than advertising SQLite as an alternate authority.
- Engineering resource telemetry ingestion, history, and status now use PostgreSQL Agent tables. The resource sample transaction still computes project activity, diagnosis hysteresis, observability events, retention, host-wide pressure, and Knowledge Sync pause control before commit.
- Streaming and completed-request LLM runtime metrics now persist through the PostgreSQL Agent telemetry repository; live Chat no longer falls back to the SQLite metrics writer.
- Agent Run creation (including atomic Dispatch-to-Run linking and start Outbox event), execution-span linking, and finalization (including Dispatch fencing, Task status update, finalized Outbox, and project audit) now use PostgreSQL without runtime SQLite fallback.
- Agent Run resume now requires PostgreSQL for stale-run recovery, persisted run/checkpoint metadata, approval/job hydration, and fenced dispatch reacquisition; the runtime feature-flagged SQLite resume fallback is disabled.
- Agent Run list/detail and cancellation endpoints now read and mutate PostgreSQL only; cancellation keeps the active Dispatch lease valid until the worker commits its fenced finalization.
- Agent action checkpoints, round progress, tool feedback, repair outcomes, dispatch lease assertions, cancellation probes, stale-run recovery endpoint, and compiler-verification attachment now use PostgreSQL paths without live SQLite fallback.
- Agent Message Bus publication, producer evidence attestation, and task-scoped message listing now use PostgreSQL only. Production SQLite writer fallback and global SQLite rowid pagination were removed; PostgreSQL listing uses the per-task sequence cursor.
- Agent project-root resolution, action-experience persistence, round-plan persistence, repair-round extension, checkpoint resume, arbitration history/label/quality reads, runtime probe health, runtime recovery-probe leases, runtime endpoint capacity ranking/claims, and Experience Memory consolidation/embedding cache now use PostgreSQL without live SQLite fallback.
- Engineering Intelligence now uses PostgreSQL for execution spans, resource policies, Acceptance mapping/evidence, Completion Judge, cognitive memory lifecycle evaluation/status/manual transitions, observability events, and fault-injection plans/results. The Engineering Intelligence API module has no live AppState SQLite pool or writer references and no Agent write-routing flag checks.
- Knowledge Graph ingest, exact/fuzzy entity resolution, confidence calibration, conflict/gap analysis, counterfactual impact, search, traversal, listing, and chat-time multi-hop graph retrieval now use PostgreSQL. Chat-time acquired-document BM25 section retrieval also reads `knowledge.artifact_terms` and related `knowledge` schema tables in PostgreSQL; it no longer queries the SQLite Knowledge catalog.
- Cognitive Memory profile, experience creation (including independent verification provenance), hierarchy consolidation/reads, experience search, export/deletion audit, and live chat-context retrieval now use PostgreSQL. The chat path no longer loads profile, experience, or similarity-linked memory context from SQLite.
- Migration 0080_agent_dag_domain_write_guards.sql guards the core DAG task/dispatch/role-state tables. Migration 0081_project_dag_scheduler.sql adds the PostgreSQL scheduler table and its write/TRUNCATE guards. Required PostgreSQL migration version is 81.
- Agent Outbox payload validation recognizes the new DAG dispatch and scheduler lifecycle event types.

The legacy SQLite DAG transaction functions and their test fixtures remain in studio_workflow.rs; they are no longer referenced by the live claim API or persistent worker. The broader Agent Run role-state persistence and all Agent Execution dispatch transitions still require a separate audit. Do not treat the Studio DAG slice as proof that the entire Agent domain is SQLite-free.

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

Complete the Studio DAG write/dispatch lifecycle in PostgreSQL: scheduler activation/configuration, atomic ready-task claim, global admission, dispatch lease renewal, worker recovery, role state, Agent Run linking, and task completion/failure. Then migrate remaining Agent execution and task-context consumers, User/Evidence message/recovery paths, Knowledge lifecycle, and Runtime/Telemetry. Only remove global SQLite pools/writers after all live routes and workers have moved. Run final full CI after those slices and source audits are complete.
Continue the Agent domain audit with Studio Workflow, task dispatch, Agent execution/checkpoint, and remaining Agent background workers. Then finish User/Evidence message persistence and execution recovery, Knowledge lifecycle, and Runtime/Telemetry. Remove global SQLite pools/writers and initialization only after every live route, worker, migration importer, and recovery path is accounted for. Run the final full CI only after implementation and source audits are complete.
Continue the User/Evidence cutover by auditing remaining QueryExecution lease/recovery and cross-domain message-link call sites, then migrate Agent/Studio task and project context paths. Finish Knowledge lifecycle persistence and Runtime/Telemetry repositories/workers. Remove the remaining global SQLite production pool/writer startup only after all live call paths and recovery workers have been migrated. Run the final full CI after implementation and source audits are complete.
Continue with the remaining User and Evidence domain paths outside Chat: QueryExecution recovery/lease workers, message/conversation persistence and message-to-execution linking, Evidence record and retrieval lifecycle APIs, Outbox consumers, and User Working Memory/Cold Archive workers. Then finish Knowledge lifecycle and Runtime/Telemetry persistence. Keep global PostgreSQL-required startup and SQLite infrastructure removal until every domain path and recovery worker is migrated. Run the final full CI only after those implementation slices and source audits are complete.
Continue the remaining domain cutover in this order: User and Evidence production read/write paths and their workers; Knowledge lifecycle repositories and generation metadata; Runtime and Telemetry persistence; Outbox consumers and recovery; then remove SQLite production initialization, pools, and queues globally. Do not start the final full CI run until all source migration slices and verification fixes are complete.

## 2027-01-02 implementation checkpoint

The following additional PostgreSQL-only production slices have been committed:

- Agent Message Bus: message publication, evidence attestations, and task-scoped sequence pagination use the Agent PostgreSQL pool. The production SQLite writer fallback and global SQLite rowid cursor are rejected.
- Agent execution: project-root lookup, experience persistence/consolidation and embedding cache, action-round persistence, repair-round extension, checkpoint resume, arbitration reads, runtime probe health/recovery, and shared runtime endpoint capacity leases no longer branch on `CRAI_POSTGRES_AGENT_WRITES` or fall back to the Agent SQLite pool.
- Engineering Intelligence: Cognitive Experience lifecycle evaluation/status/operator transitions, execution span persistence, resource policy, Acceptance links/evidence, Completion Judge, fault-injection plans/execution, and observability event writes/reads use PostgreSQL repositories.
- Navigation: production search/status/trace/catalog synchronization already use PostgreSQL repositories and the local Generation artifacts. SQLite Navigation initialization and writer helpers remain test/legacy infrastructure; they are not a reason to restore a second Navigation authority.
- Studio DAG: the production ready-task claim uses a PostgreSQL transaction, a global advisory admission lock, lease fencing, task/dispatch mutation and Outbox insertion in the same transaction. The persistent worker uses the PostgreSQL Agent pool and dispatch heartbeat renewals are PostgreSQL-backed.

### Remaining verified cutover blockers

- Startup still calls `database::initialize_split`, opens User and Agent SQLite databases, and starts both SQLite writer queues. This is intentionally not removed until all production domains and workers are migrated.
- `RuntimeManager` still accepts SQLite pool/writer constructor arguments for legacy/test compatibility even though production distributed admission selects PostgreSQL and explicitly fails closed if the PG admission store is absent. Constructor and AppState simplification remains.
- Asset Job lifecycle is not complete: job approval/claim/admission, lease/recovery, cancellation, result/QA rework, promotion, and cross-domain completion still require a full route/worker audit. Do not infer completion from the migrated project, artifact, command, or conversation slices.
- Asset Job create/revision, approval, priority, claim, result/QA, promotion, and cancellation handlers inspected in the current source are PostgreSQL-backed. The global single-active-Asset-Job admission check now takes a PostgreSQL transaction advisory lock before counting and claiming, preventing two projects on separate Backend instances from both observing an empty slot. Lease expiry/recovery and cross-domain promotion completion still need end-to-end verification.
- User and Evidence still require a full production route and worker audit, including query-execution lease/recovery, message-to-execution links, Evidence lifecycle, and cold-archive/working-memory recovery.
- Working Memory retrieval-item persistence, per-run release, and terminal/TTL reconciliation wrappers now require PostgreSQL and no longer branch on `CRAI_POSTGRES_USER_WRITES` to use the SQLite writer. The dedicated PostgreSQL cleanup worker is already the production startup path; cold-archive storage still requires a separate audit.
- Working Memory's SQLite adapter variants are now compiled only for tests; production wrappers require the PostgreSQL pool and fail closed when it is missing. Cold Archive HTTP routes and the auto-compaction worker already use PostgreSQL repositories, while the SQLite archive implementation remains legacy/test infrastructure.
- Knowledge lifecycle and generation publication/recovery need end-to-end verification beyond Navigation's metadata/term catalog.
- Outbox consumers, retry/dead-letter behavior, crash recovery, and cross-domain delivery remain acceptance blockers.
- The prior CI run exposed a Rust parse failure in `backend/src/asset.rs` at an extra closing brace (workflow run `53295967127`, head `4375d8edda18ff0942e8bca9dc2b3470834a0be5`). The current master source no longer contains that duplicate delimiter, but a later full CI run was cancelled. Build, tests, and formatting for the latest commits therefore remain unverified.

No local PostgreSQL migration was applied and no SQLite database was deleted. Cutover remains incomplete until the acceptance gates above pass.

## 2027-01-02 additional PostgreSQL cutover work

The following production call paths were moved away from SQLite routing:

- Knowledge acquisition routing no longer reads `CRAI_POSTGRES_KNOWLEDGE_WRITES`; the runtime helper now selects PostgreSQL unconditionally and fails closed when the Knowledge pool is absent. Artifact detail, claim review history, lexical acquired-Knowledge search, and chat-triggered research-request persistence use PostgreSQL. The old Knowledge SQLite branches remain source residue and must be removed after a complete call-site review.
- Project semantic symbol search and project code-context retrieval now query `agent.workspace_scan_runs`, `agent.workspace_semantic_files`, and `agent.workspace_files` in PostgreSQL. JSONB analysis is decoded as `serde_json::Value`.
- Workspace scan creation/publication, semantic-analysis reads, symbol-graph reads, and startup recovery use PostgreSQL. Incomplete staging generations are reclaimed through the scan-generation foreign keys.
- Snapshot orphan-blob and unregistered-blob startup recovery now consult PostgreSQL metadata. File deletion is followed by a conditional metadata delete that rechecks references.
- Production RuntimeManager construction now requires a PostgreSQL admission pool and does not receive a SQLite pool or SQLite Writer. SQLite constructors remain for tests/legacy adapters.
- Chat QueryExecution and Retrieval completion cross-system ledger events now append through the PostgreSQL Runtime ledger transaction instead of submitting a SQLite Writer task.
- Agent follow-up context now reads project experience consolidation/embedding cache, role-state context, inter-role messages, and producer Evidence attestations through PostgreSQL. The Agent message context builder decodes PostgreSQL JSONB references directly and no longer receives a SQLite pool.
- The standalone project symbol-search endpoint and chat project-code context use PostgreSQL workspace scan/semantic tables; no SQLite pool remains in `program_analysis.rs`.
- Production startup skips the legacy SQLite schema initializers for Engineering Intelligence, Knowledge Graph, and Cognitive Memory and refuses to proceed without the PostgreSQL Agent repository.

### Remaining source-level blockers (not cut over)

- Startup still invokes `database::initialize_split` and starts User/Agent SQLite Writer queues. They must not be removed until every remaining caller and background worker has been converted.
- `backend/src/workspace.rs` still contains many SQLite-backed project patch, project lifecycle, conversation and archive fallback branches. PostgreSQL branches exist for several operations, but the entire route surface is not yet PG-only.
- `backend/src/agent_execution.rs` still contains SQLite-backed Agent Run state, specialist/task context, dispatch helpers and recovery adapters. Some functions choose PostgreSQL when pools are supplied; the remaining direct DB/Writer call sites require a complete call-graph migration.
- `backend/src/engineering_intelligence.rs` retains SQLite transaction helpers and test/legacy paths. The PostgreSQL handlers/workers need a complete live-call-site audit before deleting SQLite infrastructure.
- `backend/src/runtime_manager.rs` retains SQLite admission adapters for tests. Production now uses the required-PostgreSQL constructor, but SQLite adapter code is still compiled.
- User/Evidence message and execution paths, Outbox consumer crash/replay semantics, Knowledge generation publication/recovery, and Asset cross-domain promotion still require end-to-end acceptance.
- SQLite database files were not deleted. No local PostgreSQL migrations, data imports, parity jobs, build, tests, or CI were run in this implementation pass.

## 2027-01-02 follow-up: Knowledge evaluation and artifact lifecycle

- Knowledge acquisition evaluation dataset create/list/run and artifact evaluation history now use PostgreSQL-only repositories; the SQLite fallback branches were removed from these handlers.
- Evaluation dataset creation and evaluation-result persistence enqueue Knowledge Outbox events in the same PostgreSQL transaction as their domain rows.
- Extracted Knowledge artifact persistence now adds a stable knowledge.artifact.committed Outbox event in the same transaction as artifact, lexical terms, and extracted claims.
- Source-version extraction now reads only PostgreSQL source-version metadata, validates the archived source bytes against the stored SHA-256 before extraction, and commits the extracted artifact plus lexical index through the PostgreSQL repository.
- Knowledge structuring now reads the extracted artifact from PostgreSQL and persists structured artifact, lexical terms, and unverified claims through the PostgreSQL artifact commit path. Its former SQLite write/read fallback was removed.
- These are source-level changes only. They have not been compiled or exercised against a live PostgreSQL instance; migration application, Outbox consumer delivery/replay, and CI remain unverified.

## 2027-01-02 follow-up: Cognitive lifecycle worker

- Added a PostgreSQL lifecycle evaluator for Cognitive Experiences. It selects due rows with row-level locking and SKIP LOCKED, validates independent verification provenance, advances the evaluation cursor, and appends lifecycle state transitions.
- Cursor updates, lifecycle events, and the corresponding Agent-domain Outbox event are committed in one PostgreSQL transaction. The production startup now launches this PostgreSQL worker instead of the SQLite Writer-backed worker.
- The old SQLite lifecycle evaluator remains as legacy/test code and must be removed only after the remaining test adapters are reviewed.
- No live PostgreSQL execution, Rust compilation, tests, or CI result is available for this change. The query and migration compatibility therefore remain unverified.

## Verification checkpoint

A consolidated Windows CI run is requested for the current PostgreSQL cutover changes. Until the workflow completes, formatting, compilation, Clippy, tests, release build, and frontend checks must all be treated as unverified. A passing CI run would validate repository build/test gates only; it would not prove local PostgreSQL migration application, data parity, live Outbox recovery, or operational cutover.

## 2027-01-02 follow-up: Acquisition and Agent execution telemetry

- `acquire_knowledge_source` is now PostgreSQL-only for research-request validation, candidate validation, canonical source lookup, source-version persistence, and request/candidate completion. The SQLite metadata transaction and its fallback branches were removed.
- Acquisition commit errors are reconciled against the immutable `(source_id, content_sha256, archive_relative_path)` identity before returning. If the commit outcome cannot be established, the archived bytes are retained and the response reports the reconciliation state rather than risking deletion of a file that may already be referenced.
- Agent execution span start/finalization now has direct PostgreSQL APIs and the active chat/dispatch call sites use them without submitting through the SQLite Writer. The old queued helpers remain only as legacy/test compatibility and must not be reintroduced into production call paths.
- Removed the unused SQLite pool clone from the chat request path.
- The production Navigation trace writer already uses PostgreSQL; remaining SQLite Navigation initialization and helpers are test-only in the inspected call paths. A complete repository-wide SQLite audit and startup removal are still outstanding.
- Source changes are committed, but compilation, tests, and live PostgreSQL reconciliation have not been confirmed. Current Windows CI run is pending/in progress and must be checked before claiming validation.

## CI failure triage: Asset revision handler syntax

- Windows CI run `53304140334` failed at the initial `cargo fmt` parse stage, before compilation or tests. The reported error was an unclosed delimiter in `backend/src/asset.rs` inside `create_asset_revision`.
- Added the missing function-closing brace after the PostgreSQL-only revision creation block in commit `13c73fce4292e339c3257b960677a1be229a61e0`.
- A new Windows CI run `53304610168` was queued for the syntax fix. No build/test success is claimed until that run completes.

## 2027-01-02 follow-up: User conversation PostgreSQL authority

- Removed the SQLite fallback from the Knowledge Search catalog-count path; it now queries the PostgreSQL Navigation catalog directly.
- User conversation save/list/detail/delete/archive/restore APIs now use PostgreSQL directly. Their SQLite repository fallback branches were removed from these HTTP handlers.
- Production User routing no longer depends on `CRAI_POSTGRES_USER_READS` or `CRAI_POSTGRES_USER_WRITES`; those helpers are forced to PostgreSQL in non-test builds. SQLite test fixtures remain isolated behind `cfg(test)` while Workspace/Project test adapters are still being migrated.
- User conversation save, personal delete, archive/restore, and archived conversation delete now enqueue User-domain Outbox events inside the same PostgreSQL transaction as the domain mutation. User events currently have no required downstream consumer configured; this is an event ledger record, not a claim that a User Outbox consumer exists.
- The remaining `workspace.rs` Project/Patch/Task/Conversation helper paths still contain SQLite pool/Writer references and require further PostgreSQL migration. Startup still initializes SQLite and starts the Writer queues; neither has been removed yet.
- These are source changes only. Rust formatting/build/tests and PostgreSQL runtime behavior remain unverified pending the next Windows CI run and the operator's local validation.

## 2027-01-02 follow-up: Workspace User and Patch Proposal repositories

- User conversation create/list/detail/delete/archive/restore endpoints now use PostgreSQL directly; the handler-level SQLite fallback branches were removed. Production User routing helpers are no longer controlled by `CRAI_POSTGRES_USER_READS` / `CRAI_POSTGRES_USER_WRITES`; SQLite fixture routing remains test-only while other Workspace/Project adapters are still under migration.
- User conversation save/delete/archive/restore mutations now append User-domain Outbox events in the same PostgreSQL transaction as their domain change. No User downstream consumer is configured yet, so these events are durable records with zero required consumers, not proof of an active User consumer.
- Patch Proposal create/approve/reject handlers now use PostgreSQL directly. Create/approve/reject persist domain state, patch event, project audit, and Outbox event in one transaction. Rejection also updates linked Patch Batch state, linked Agent Run outcome, and Agent Experience records in the same transaction.
- Knowledge Search catalog count no longer has a SQLite fallback.
- HNSW manifest validation now requires the SHA-256 fingerprint of the exact source embedding JSONL. Full and incremental HNSW builds persist that fingerprint, and legacy manifests with missing/malformed fingerprints are rejected rather than silently treated as compatible.
- Remaining Workspace Project/Patch Batch/Task operations still contain SQLite Writer/Pool paths. Startup still creates SQLite pools and Writer queues. Elasticsearch workspace lifecycle metadata is still stored in the shared ES metadata index; PostgreSQL recovery-ledger ownership remains to be implemented.
- Source changes are committed but not locally compiled or tested. CI and local PostgreSQL verification remain outstanding.

## 2027-01-02 follow-up: Snapshot PostgreSQL cutover

- Snapshot create/list/detail/restore handlers now use PostgreSQL `agent.snapshots`, `agent.snapshot_blobs`, and `agent.snapshot_files` directly. The handler-level SQLite read/write branches were removed.
- Snapshot creation now persists its project audit and `agent.snapshot.created` Outbox event in the same PostgreSQL transaction as snapshot metadata and file references. Blob bytes remain in Local Storage and metadata remains PostgreSQL-owned.
- Project deletion now invokes the PostgreSQL Snapshot orphan-blob collector instead of the SQLite Writer-backed collector.
- SQLite Snapshot collector helpers remain in the module for legacy/test cleanup and have not yet been removed. Workspace Project/Patch Batch/Task APIs still contain other SQLite Writer/Pool references.
- Snapshot file creation and PostgreSQL metadata commit remain a cross-resource lifecycle: failed metadata commits can leave unreferenced blobs, which the PostgreSQL collector reclaims on a later maintenance pass. This path has not yet been exercised against a live PostgreSQL instance.

## 2027-01-02 follow-up: Workspace Project, Task and Patch Batch cutover

- Workspace Project create/connect/update/delete handlers now use PostgreSQL directly; their handler-level SQLite repository and Writer fallback paths were removed. Project create/connect continue to use the Agent Outbox as the durable cross-domain archive-conversation synchronization path.
- Project Task list/create and ready-task dependency/lease diagnostics now query PostgreSQL directly. Task creation appends project audit and Outbox events in the same transaction.
- Patch Proposal apply/rollback/recovery and lock acquisition/release now use PostgreSQL; Patch Proposal create/approve/reject/apply/rollback/recovery mutations append Outbox events with their PostgreSQL state changes.
- Patch Batch create/list/detail/approve/apply/rollback now use PostgreSQL rather than the SQLite Writer. Create/approve/apply/rollback persist Outbox events transactionally. PostgreSQL workspace impact analysis was ported from the former SQLite-only analysis and is now used during Patch Batch creation.
- Snapshot create/list/detail/restore and post-project-delete blob reclamation now use PostgreSQL metadata; Snapshot creation also writes its Outbox event transactionally.
- `workspace.rs` no longer references `AppState.agent_db` or `AppState.agent_writer` in active HTTP handlers. SQLite transaction helper types and compatibility/test functions remain in the module and require a separate isolation/removal pass.
- Startup still initializes SQLite databases and Writer queues for legacy migration/preflight and other background code. Do not remove those startup resources until every remaining module has been audited and any one-time migration tooling is isolated from normal runtime.
- No Rust compile/test or live PostgreSQL verification is claimed for these changes.

## 2027-01-03 follow-up: lifecycle schema and ANN provenance correction

- Added PostgreSQL migration 0082 to align Cognitive Experience lifecycle event and evaluation-cursor foreign keys with the actual `agent.cognitive_experiences` repository table. Migration 0061 had pointed those foreign keys at `agent.agent_experiences`, while the PostgreSQL lifecycle worker selects from `agent.cognitive_experiences`.
- Migration 0082 checks for lifecycle rows whose experience IDs do not exist in `agent.cognitive_experiences` and aborts rather than silently orphaning or deleting those records. The migration must be applied and its precondition checked in the user's PostgreSQL environment during final verification.
- PostgreSQL startup schema validation now requires migration version 82 and the Cognitive Experience lifecycle tables, preventing startup against an older/incompatible schema.
- Fixed the HNSW full-build report to return the source embedding fingerprint captured by the build preflight. The previous expression referenced `current_hash`, which was not defined in the full-build function; this was a source-level compile defect.
- HNSW graph/data payload checksum fields remain unpopulated and full payload integrity verification remains outstanding. Do not claim the ANN artifact integrity gate is complete.
- These changes are implementation changes only. No PostgreSQL migration was applied to the user's local database, and no Build/Test/CI or data-parity result is claimed.


## 10. Universal Agent/LLM Workspace migration gap

The Architecture Constitution and `docs/EPHEMERAL_COGNITIVE_WORKSPACE.md` now define Elasticsearch as the shared, disposable working surface for every Agent/LLM reasoning execution. Source inspection confirms this contract is **not yet universal**:

- `backend/src/agent_execution.rs` still contains a legacy task-scoped shared workspace projection through `workspace_manager::persist_shared_agent_workspace`.
- `backend/src/workspace_manager.rs` writes `_agent_workspace` into `project_tasks.details_json` through a SQLite transaction. This persists transient role/stage summaries and handoff state in the wrong store.
- Agent execution context construction still reads `_agent_workspace` from PostgreSQL task details in at least one PostgreSQL-backed path.
- Agent action results are staged into ES for executions with a resolved Cognitive Workspace, but the helper returns zero records when no workspace is found. Some callsites log and continue, so this is not yet a guaranteed universal workspace contract.
- Legacy Agent execution has both PostgreSQL and SQLite branches. Migrating the workspace projection requires a durable task-to-execution/workspace identity and ES lifecycle integration, not a direct replacement of the SQL UPDATE alone.

Required implementation sequence:

1. Define and persist the minimal task-to-run/execution identity and workspace lifecycle metadata in PostgreSQL.
2. Ensure every Agent run and child role execution creates or joins the correct ES Workspace before reasoning begins.
3. Replace `persist_shared_agent_workspace` with ES workspace record writes and reads, including handoff/revision/status projection.
4. Remove `_agent_workspace` reads/writes from `project_tasks.details_json` and update tests to assert ES behavior and durable PG control metadata separately.
5. Make missing/unavailable workspace a defined execution failure/recovery state for reasoning paths; do not silently skip staging.
6. Route all LLM/Agent context construction through bounded workspace retrieval, then delete workspace records on terminal execution with crash/TTL recovery.

Do not remove the existing SQLite Agent execution path until its callers and durable state transitions are migrated coherently. This audit entry is based on source inspection; it is not a Build/Test/CI result.


### 12. Universal ephemeral workspace review and Agent execution binding foundation

The target architecture has now been formally reviewed and approved with implementation conditions in `docs/architecture/universal-ephemeral-workspace-design-review.md`. The review clarifies that one logical Agent collaboration uses one root workspace; child execution IDs retain their own fencing/telemetry identity but bind to the root workspace. Independent background reasoning executions receive independent roots. It also documents the PostgreSQL/Elasticsearch saga boundary, server-side isolation, bounded retrieval, cleanup fencing, explicit result promotion, and failure handling.

Implementation commits on master:

- `1e1d8dce7970e650e152c48a34183357926643d0`: architecture design review.
- `a477bca957cd99cc041636a4c74348b49e53d6e1`: clarify root workspace versus child execution identity and require Elasticsearch in production configuration.
- `cff397164ae275c81f504792edf24845ce523e78`: PostgreSQL migration 0083 adds `agent.execution_workspace_bindings`, mapping durable Agent execution identities to a shared workspace without storing workspace bodies.
- `953b6f447f002696416e98e39e9d1923f9cb754e`: PostgreSQL binding repository primitives and startup foundation requirement version 83.
- `94afdb428d442489349133ceedaf9dda61a9c7d3`: trusted Elasticsearch workspace identity resolver.
- `8fd9b7fd0a5e319dc5e6b81b564b4eaf2a3087ef`: Chat-associated Agent action dispatch now binds the Agent Run identity to its parent QueryExecution workspace.
- `d76bba082daa0cf75dbe073b86d027a5150460e2`: strict workspace index/search APIs.
- `f0029dc90478786cb42f8fa12093195cb7032ed7` and `1ddf8d5572dce59a4ce14c4b43d3595af2c7c20b`: Agent result staging and Agent context lookup fail closed when the required workspace is missing or unavailable.

This is a foundation, not universal Agent migration completion. Confirmed remaining gaps in the current source include:

- `workspace_manager.rs` still writes `_agent_workspace` into SQLite `project_tasks.details_json`.
- Agent task/role state persistence still has code paths that store full `output_json` payloads in PostgreSQL and legacy SQLite role-state tables. These outputs must be classified: compact durable control/status versus transient role content. Transient content must move to ES; the PG state rows should retain only compact state and stable references.
- The PG same-run context builder still reads `_agent_workspace` from `project_tasks.details_json`.
- The new execution binding is currently registered from the Chat-associated Agent action dispatch path. Top-level Agent Run creation, task-scoped child execution, reviewer/tester role invocation, independent background reasoning, and full workspace lifecycle ownership still need integration.
- Existing permissive workspace methods remain for legacy callers; every reasoning-path caller must be audited and moved to strict workspace APIs before the permissive methods can be removed.
- The binding table migration and new repository methods have not been applied to or exercised against the user's local PostgreSQL instance in this session.

No Build, unit/integration tests, local database migration, data parity check, or CI success is claimed for these commits. The user must still perform the final Write Freeze, traffic cutover, SQLite DB removal, and rollback validation.


## 2027-01-03 follow-up: Bound Agent role output staging

- The fenced Agent role-state persistence path now checks for an existing PostgreSQL execution-to-workspace binding before persisting role output.
- When an active binding exists, the full role output is staged in the shared Elasticsearch `AgentResults` workspace under a deterministic `source_id`. PostgreSQL receives compact role status metadata, a stable workspace record reference, and bounded evidence references instead of the full output body.
- Agent role output staging now fails closed when the run has no active PostgreSQL workspace binding; it no longer falls back to persisting transient output bodies in PostgreSQL. Independent Agent roots and background reasoning still need their own workspace creation/retained-lease lifecycle.
- The Elasticsearch write and PostgreSQL fenced role-state update are not a cross-store atomic transaction. A failure or lease race can leave a transient record until workspace cleanup. The next lifecycle pass must attach and enforce dispatch fencing metadata during retrieval and reconcile failed staging through the PostgreSQL recovery ledger.
- No compilation or test result is claimed for this change. The previous Windows CI run failed in Backend `cargo check` on pre-existing repository issues including duplicate PostgreSQL function definitions, missing `chrono` dependency wiring, and a missing `serde_json::json` import. The new Agent staging commit has not yet received a CI run.


## 2027-01-03 follow-up: Agent root binding, transient projection removal, cleanup ledger, and ANN integrity

- Project QueryExecution roots now persist a PostgreSQL execution-to-Elasticsearch workspace binding immediately after workspace creation. This closes the previous gap where the ES root existed but the durable binding was only registered later from Agent action dispatch.
- Agent Runs with a parent execution now resolve the parent's durable root binding and join the same workspace before role output can be persisted. The later dispatch binding remains idempotent and must match the same root/workspace identity.
- The legacy `workspace_manager::persist_shared_agent_workspace` compatibility path no longer writes `_agent_workspace` summaries, handoffs, or evidence references into SQLite `project_tasks.details_json`. The same-run context builder no longer reads that projection. The existing test now asserts that task details do not contain `_agent_workspace`.
- PostgreSQL workspace binding lifecycle state is updated when delivery cleanup is requested. The binding set moves to `closing` before ES cleanup, then to `cleaned` only when records were deleted or `cleanup_pending` when cleanup is deferred/failed. This is a durable cleanup marker, not yet a complete startup recovery worker.
- ANN artifact schema version 3 now stores a deterministic SHA-256 checksum over all immutable payload files, excluding the manifest itself. Full payload checksum verification is performed by `validate_artifact`; a tampering regression test was added. Existing schema-v2 ANN artifacts are intentionally rejected and must be rebuilt from their source embedding generation.
- Added a shared Unix timestamp helper to Backend startup code, corrected raw SQL error serialization, replaced unsupported SQLx `QueryBuilder::push_identifier` calls with explicit double-quoted identifier escaping, fixed SQLite Row trait imports, and removed a stale RFC3339 conversion on a string timestamp.

### Remaining acceptance gaps after this pass

- The current change set has not been compiled or tested. No CI run was started for these commits.
- Agent Runs without a parent QueryExecution still need an independently owned root workspace and a retained lease lifecycle. They must not fall back to an unbound durable output path.
- The cleanup ledger records state transitions at delivery ACK, and a 30-second PostgreSQL recovery worker now scans `closing` / `cleanup_pending` roots, retries ES cleanup, and marks a root `cleaned` when the workspace is absent or deletion completes. Runtime crash/restart behavior remains unverified.
- Child-role dispatch and output staging must be audited for every non-chat and background path. Legacy SQLite Agent execution functions still exist and require caller-by-caller isolation/removal.
- Domain Outbox consumer implementations and scheduler functions remain compile blockers in the current Backend source; consumer registration and durable delivery/replay are not complete.
- HNSW payload checksum validation is present in the artifact validation path, but startup/recovery must ensure every active generation passes that validator before being admitted.


## 2027-01-03 follow-up: Workspace cleanup recovery worker

- Added a PostgreSQL query for root workspace bindings in `closing` or `cleanup_pending`.
- Added a backend-owned 30-second recovery worker. It checks whether the root workspace still exists in Elasticsearch, retries the fenced cleanup operation, and updates all root/child binding rows to `cleaned` when the workspace is absent or deletion completes.
- If ES cleanup is deferred because active admissions/tasks remain, the worker leaves the durable state pending for a later pass. ES lookup/cleanup failures are logged and retain the pending state.
- This worker is source-level implementation only. It has not been compiled or exercised under process crash, concurrent cleanup, or live PostgreSQL/Elasticsearch conditions.


## 2027-01-03 follow-up: Fail-closed Agent output admission

- Agent role output staging now requires an active PostgreSQL execution-to-workspace binding. Missing binding, missing PostgreSQL, or a non-active lifecycle state rejects the role output before persistence.
- This removes the previous unbound legacy fallback that could persist the full transient role output in PostgreSQL.
- Chat-associated Agent Runs join their parent QueryExecution root before role output persistence. Independent Agent/background roots remain unavailable until their own workspace ownership and retained lease lifecycle is implemented.
- This intentionally prioritizes storage-boundary correctness over silently accepting an execution without its required workspace.


## 2027-01-03 follow-up: Domain Outbox confirmation workers

- Added one generic lease-fenced confirmation worker for Agent, Knowledge, Asset, and Evidence domain Outboxes.
- Each worker claims events using PostgreSQL `FOR UPDATE SKIP LOCKED`, validates the immutable event identity/payload against the durable row, computes a deterministic payload digest, and acknowledges only the exact worker lease generation and registered consumer identity.
- Failed verification/acknowledgement is NACKed through the PostgreSQL retry schedule; exhausted events are moved to dead-letter state by the periodic sweep.
- These consumers intentionally do not materialize permanent Elasticsearch copies. Domain records are already durable in PostgreSQL; the Outbox consumer records the required delivery receipt.
- This is not a complete implementation of domain-specific external side effects. Any event requiring a non-PostgreSQL action must have an explicit consumer and idempotent handler before the domain can claim that side effect is complete.
