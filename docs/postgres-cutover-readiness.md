# PostgreSQL cutover readiness

## Current operating mode

PostgreSQL is an initialized migration foundation and an opt-in repository target.
SQLite remains the authoritative runtime store. Setting `CRAI_POSTGRES_URL`
does not move API reads or writes to PostgreSQL.

Migration 0015 creates the User-domain tables empty. Attachment bytes remain in
the configured external storage backend.

## Implemented repository surface

- Conversations: create, get, list, atomic save with supplied messages, archive/unarchive, title update.
- Personal conversations: delete with a project-ownership guard.
- Archives: list with message counts, restore, and delete with archive and
  project-ownership guards.
- Messages: create, list, get.
- Attachments: create metadata, list by message, delete metadata.

These are repository primitives, not HTTP integration. The atomic save operation
protects conversation ownership and message ownership in one PostgreSQL
transaction, but it does not yet migrate the cross-store QueryExecution /
RetrievalRun evidence-link operation. Existing conversation and archive
handlers in `workspace.rs` still use SQLite.

## Cutover blockers

1. **HTTP integration:** API reads and writes still use SQLite. Project ownership
   checks and Evidence Envelope linking currently span SQLite User and Agent stores.
2. **Data migration:** no automatic User-domain copy from SQLite to PostgreSQL
   occurs at startup. The target tables can be empty.
3. **Evidence linkage:** save currently links QueryExecution/RetrievalRun records
   in the SQLite transaction. A PostgreSQL replacement needs a transactional
   design for these references.
4. **Attachment lifecycle:** PostgreSQL stores metadata only. Existing blob
   ownership, cleanup, and path validation must be preserved.
5. **Parity verification:** no production gate compares counts and deterministic
   row digests for conversations, messages, and attachments.
6. **Rollback:** no reverse replication or write-freeze protocol is implemented.
   Switching reads back after PostgreSQL writes could lose data.
7. **Operational verification:** deployed migration, Windows runtime, load, and
   failure recovery have not been verified against the user's database.

## Required cutover sequence

1. Keep SQLite authoritative and add read-only PostgreSQL parity inspection.
2. Implement resumable User-domain import with stable IDs, deterministic
   ordering, row counts, and per-table checksums.
3. Verify project ownership, Evidence Envelope JSON, message ordering, and
   attachment metadata. Resolve all mismatches.
4. Add PostgreSQL read-only feature selection only after parity passes.
5. Implement a transactional write strategy. Naive dual writes are unsafe
   because SQLite and PostgreSQL cannot share one transaction. Use a durable
   outbox with idempotent event IDs and replay monitoring, or a controlled
   write freeze and one-way cutover.
6. Add an explicit cutover state and fail-closed startup checks. Do not select
   a store based only on connection availability.
7. Freeze writes, drain writers, final-sync, verify checksums, then switch the
   authoritative store.
8. Keep a rollback window and reverse-sync or write-freeze rollback procedure.
   Retire SQLite User-domain writes only after rollback safety is established.

## Acceptance criteria

- Every relevant HTTP route has a documented PostgreSQL implementation.
- Project-owned conversations cannot be deleted through personal endpoints.
- Evidence Envelope references remain valid and auditable.
- Message ordering and archive semantics match the current API contract.
- Attachment metadata and external blob lifecycle semantics are preserved.
- Source/target counts and checksums match after final sync.
- Restart during import/replication resumes without missing or duplicate rows.
- Store selection is explicit, observable, and fail-closed.
- Rollback is exercised before SQLite is retired.

## Completion assessment

The PostgreSQL foundation and import-control primitives are implemented, but
application cutover is incomplete. Overall CRAI completion cannot be inferred
from this database work alone; it requires a separate inventory of product
phases and acceptance criteria.

## Explicit User-domain import operation

`postgres::import_user_domain_from_sqlite` copies the SQLite User-domain
`conversations`, `messages`, and `attachments` tables into PostgreSQL in one
transaction, reading source rows in pages of 500. It preserves IDs, project and
message ownership, archive state, timestamps, Evidence Envelope JSON, and
attachment metadata. Replays update rows only when their ownership relation is
unchanged; ownership conflicts abort the transaction. Invalid Evidence Envelope
JSON or timestamps that PostgreSQL cannot parse also abort the transaction.

This operation is deliberately not called automatically at startup and does not
delete or modify SQLite data. It is an import primitive, not proof of parity:
row counts and deterministic content checksums must still be compared, and
cross-store Evidence linkage must be migrated before HTTP handlers can switch.


## Evidence execution history

Migration 0018 creates PostgreSQL Evidence tables for QueryExecution, RetrievalRun,
retrieval channel hits, and retrieval fallbacks. The repository exposes
`import_evidence_from_sqlite` and the ordered
`import_user_and_evidence_from_sqlite` orchestration helper. User-domain rows
are imported first because Evidence rows can reference PostgreSQL messages.
Each domain commits independently, so a failure in the Evidence import does not
roll back the already committed User-domain import; rerunning is designed to
replay both domains safely.

The PostgreSQL Evidence link primitive
`pg_link_execution_records_to_message` validates the RetrievalRun-to-QueryExecution
relationship and updates both message links in one Evidence transaction. It is
not yet wired into the HTTP save handler. The current HTTP save path still uses
the SQLite User Writer transaction, which atomically persists messages and
links execution records in the SQLite database. Cross-database atomicity and
cutover orchestration remain unresolved, so handlers must not be switched yet.


## Read-only User and Evidence parity gate

`verify_user_and_evidence_identity_parity` compares source and target row
counts and verifies that every SQLite primary-key identity exists in the
corresponding PostgreSQL table for conversations, messages, attachments,
QueryExecutions, RetrievalRuns, retrieval channel hits, and retrieval fallbacks.
It is read-only and fails closed on a count mismatch or missing source identity.
`import_and_verify_user_evidence` runs the replay-safe import sequence and then
this identity gate. This is an identity/count gate, not a full content checksum:
field-level digests, concurrent-write freeze, and a final delta pass remain
required before any handler cutover.


## Domain cutover control plane (migration 0019)

Migration 0019 adds a persistent per-domain migration state ledger, an idempotent
domain outbox with bounded retry/dead-letter fields, consumer delivery receipts,
and an append-only cutover audit. It creates the Agent, Runtime, Knowledge, and
Telemetry schemas explicitly. This is control-plane infrastructure only: it
does not create the complete native domain table set, redirect HTTP handlers,
or approve a cutover. Application writes remain on SQLite until each domain has
a complete repository implementation, content-level parity, replay verification,
and an operator-approved rollback window.

Cross-database atomicity is not claimed. An outbox event must be committed in
the same database transaction as its owning aggregate; consumers must use the
unique idempotency key and delivery receipt to make retries safe. Existing
SQLite writes are not automatically dual-written by this migration.


## Outbox retry and dead-letter lifecycle

The PostgreSQL outbox repository now exposes explicit negative acknowledgement,
retry-budget exhaustion, and operator-reviewed dead-letter requeue operations.
Retries use bounded exponential backoff; exhausted events are not silently
dropped and require an explicit requeue action. These primitives are not yet
wired to every existing SQLite writer or projection consumer. No existing
domain is considered migrated merely because these operations are available.


Migration 0020 adds an explicit required-consumer count to each outbox event.
Acknowledgement records a consumer receipt and only marks the event processed
after the configured number of distinct consumers have acknowledged it. The
default remains one consumer for backward compatibility.


## Reviewed Agent/User bulk import orchestration

`inspect_reviewed_sqlite_import_coverage` reports each inventoried table as
ready or blocked based on ownership review, approved copy/rebuild mode, target
schema, acyclic dependency order, and migration-run state. It does not approve
DDL or alter data.

`import_all_reviewed_sqlite_domains` runs the existing dependency-ordered,
checkpointed importer for the User and Agent SQLite sources. Target DDL must
already have been explicitly reviewed and applied. Each table retains its
existing per-batch source/target readback checksum and resumable checkpoint.
This is an import orchestration primitive, not a handler cutover and not a
claim that Knowledge/Telemetry data is stored in these two SQLite databases.


## Startup import coverage visibility

When PostgreSQL is configured, startup now inventories the User and Agent
SQLite databases and logs reviewed-import coverage for each source. It reports
ready and blocked table counts and prints up to twelve blocked table reasons.
This is observability only: startup does not apply reviewed DDL, import data,
or change SQLite authority.


## PostgreSQL Runtime admission repository

Migration 0021 adds PostgreSQL equivalents for the shared Runtime admission
limits, priority waiters, and expiring slot leases. Repository primitives now
support enqueue/refresh, atomic queue-head slot acquisition, renewal, and
release. Queue aging preserves the existing 30-second priority promotion rule.
Capacity changes fail while active leases exist.

These primitives are not yet wired into RuntimeManager. RuntimeManager still
uses the SQLite Writer-backed admission path, so this migration must not be
interpreted as a live Runtime cutover. A later integration must preserve waiter
registration, cancellation cleanup, lease renewal/loss detection, and all
failover endpoint behavior before changing the authoritative store.


## RuntimeManager PostgreSQL admission integration

When PostgreSQL is configured at startup, RuntimeManager now receives the
PostgreSQL Runtime pool and uses the PostgreSQL admission repository for
cross-process waiter registration, priority/aging queue arbitration, slot
acquisition, lease renewal, and release. SQLite Writer-backed admission remains
the fallback only when no PostgreSQL Runtime pool is configured.

The in-flight lease is monitored by a renewal task. A failed renewal marks the
lease lost; RuntimeManager checks that state before dispatch and RuntimeLease
also exposes the existing admission-validity check. Dropping the lease stops
renewal and asynchronously releases the PostgreSQL slot, with TTL expiry as
crash recovery.

This changes the live admission authority when CRAI_POSTGRES_URL is configured.
All Backend instances sharing a Runtime endpoint must be restarted together
during deployment; mixed old/new instances would otherwise arbitrate against
different stores. Runtime resource-pressure sampling still reads the existing
SQLite engineering telemetry source. Runtime admission does not migrate Agent
run lifecycle, model state, or other Runtime data.


## Agent execution repository foundation (migration 0022)

Migration 0022 introduces PostgreSQL tables for Agent run identity/lifecycle,
revisioned role state, execution-stage state, action rounds, and action
checkpoints. The repository exposes create/status operations, ownership-scoped
role/execution-state upserts, and a transactional checkpoint operation that
writes the checkpoint, updates the run projection, and advances the round
projection together.

Checkpoint replay is idempotent only when the existing action type, action JSON,
and result JSON match. Reusing the same run/round/index with different content
fails with an explicit conflict. Project/run ownership is checked on writes.

This is a repository foundation, not an Agent execution cutover. Existing
Agent execution handlers and workers still use SQLite, and this migration does
not import existing Agent data. Do not enable PostgreSQL as the Agent source of
truth until all dependent tables, task-role state, dispatch leases, patch/job
links, recovery paths, and parity/rollback gates have been migrated and
verified.


## Agent DAG dispatch and task-role repository (migration 0023)

Migration 0023 adds the Agent-owned task projection, dispatch lease rows, and
task-scoped role states. The fenced role-state repository operation validates
project/task/run/dispatch identity and lease owner, epoch, status, and expiry,
then persists both run-level and task-level role state in one transaction.
Stale or reassigned workers are rejected.

This does not yet port DAG scheduling, shared Agent Workspace updates, inter-role
messages, evidence attestations, dispatch claim/reclaim/retry, or repair/job
links. The SQLite Agent writer remains authoritative for those workflows and
for the current HTTP/worker call paths. Migration 0023 is schema/repository
foundation only; it does not copy existing rows.


## Inter-Agent messaging and evidence attestations (migration 0024)

Migration 0024 adds ordered task-scoped messages, monotonic per-run/task
sequence cursors, delivery idempotency records, and evidence attestations.
Message publication validates the active dispatch lease owner and epoch while
holding the dispatch row lock, then allocates the sequence and inserts the
message in one transaction. Attestations require a 64-character hexadecimal
SHA-256 and are bound to the exact message/project/run/task and sender role.

These APIs are not yet called by Agent workers. Delivery scheduling, cursor
consumption, message acknowledgement, and SQLite-to-PostgreSQL data import
remain outstanding; SQLite continues to own the live messaging workflow.


## Agent dispatch claim and delivery idempotency APIs

The Agent repository now exposes task dispatch claim with expiry reclamation and
monotonic lease epochs, fenced dispatch state transitions, and idempotent
message-delivery recording. Claim operations lock the task row, expire stale
active leases, and rely on the active-task partial unique index as a final
concurrency guard. State transitions require matching dispatch/project/owner/
epoch and an unexpired lease.

These primitives are still not wired into the SQLite-backed DAG scheduler or
worker loop. Retry/backoff policy, run assignment, scheduler parallelism,
transactional shared-workspace updates, and live delivery consumption remain
outside this repository-only increment.


## Agent repair and experience repository (migration 0025)

Migration 0025 adds bounded repair attempts, repair lifecycle state, strategy
attempt history/memory, patch-batch links, Agent experiences, and project
experience consolidations. Repository primitives now support ownership-checked
repair attempt creation, lifecycle upsert, idempotent experience append, and
revision-monotonic consolidation updates with SHA-256 format validation.

The strategy-attempt and strategy-memory read/update workflows, patch-batch
cross-domain FK validation, and live Agent repair/experience worker integration
are not yet migrated. These tables are currently additive and empty until the
reviewed import process is run.


The Agent repair/experience repository was extended with strategy-attempt
persistence, cumulative strategy-memory counters, and timestamp-monotonic
embedding consolidation persistence. Verified-success and unresolved counters
advance only for matching outcomes; the last verified run is retained when a
later outcome is not verified. These primitives do not yet replace the live
SQLite repair coordinator or experience consolidation worker.


## Cross-domain outbox and Agent operational ledgers (migration 0026)

Migration 0026 adds a transactional Agent outbox with idempotency keys,
SKIP LOCKED claiming, lease epochs, delivery completion, retry scheduling and
dead-letter transition. It also adds PostgreSQL ledgers for Agent-to-Asset job
links, arbitration labels, Runtime probe health and Runtime pool leases.

The outbox is a durable delivery primitive; it is not yet connected to every
Agent/Asset/Knowledge write transaction. Existing SQLite workflows remain
authoritative, and cross-domain event producers/consumers still require
transaction-boundary integration and reconciliation.


## Knowledge acquisition repository foundation (migration 0027)

Migration 0027 adds PostgreSQL metadata tables for research requests/candidates,
sources, source versions, extracted/structured artifacts, artifact terms,
claims/reviews, acquisition evaluation datasets/cases/results, and refresh
schedules. Repository primitives now upsert source metadata, register immutable
source versions by content digest, and persist artifacts only when the supplied
SHA-256 matches the content bytes.

Archive payloads remain external files; this migration stores their relative
locators and metadata only. Knowledge acquisition workers, search/index
projection, filesystem archive lifecycle, claim-review orchestration, and
SQLite-to-PostgreSQL import are not switched by this change.


## Native Runtime / MoE telemetry repository (migration 0028)

Migration 0028 adds telemetry-native runtime snapshots and per-layer MoE
counters. The repository validates process/time values, KV and cache capacity
bounds, non-negative counters, layer index uniqueness, and resident-expert
bounds. A snapshot and all layer rows are persisted in one transaction;
duplicate project/runtime/timestamp snapshots are treated as idempotent replays.

The HTTP telemetry endpoint and existing SQLite writer remain authoritative.
This PostgreSQL repository is not yet connected to the endpoint or RuntimeCore
telemetry publisher, and retention/partitioning policy remains to be defined.


Knowledge repository follow-up: claim creation, append-only claim-review
recording, claim validation projection updates, and bounded review history
reads are now available. Review insertion and claim status projection update
share a transaction. Supported assessments mark a claim verified; contradicted
or conflicted assessments mark it conflicted; insufficient evidence leaves it
unverified. This is repository behavior only and does not change the live
Knowledge HTTP/worker path.


## Native Runtime telemetry endpoint integration

When PostgreSQL is configured, the native Runtime telemetry HTTP endpoint now
writes snapshots and layer counters through the PostgreSQL telemetry pool and
reads its history from the same store. Without PostgreSQL configuration, the
existing SQLite writer/read path remains the compatibility fallback. This is
a domain-scoped storage switch for telemetry only; it does not imply that the
other SQLite-backed Agent or Knowledge workflows have been migrated.


Knowledge repository coverage was extended with research-request creation and
state transitions, candidate upsert, refresh-schedule upsert, bounded due
schedule listing, and compare-and-set refresh completion. Refresh failures
increment a bounded backoff counter; successful refreshes reset it. These
primitives are not yet invoked by the existing SQLite-backed acquisition and
refresh workers.


## Per-table checksum and guarded cutover control plane (migration 0029)

Migration 0029 adds per-table source/target row-count and SHA-256 checksum
records plus explicit required-table declarations. Repository operations can
record monotonic source revisions, evaluate domain parity across all recorded
tables, freeze a parity-verified domain with an audit record, and approve a
cutover only after freeze while establishing a bounded rollback window.

The checksum API consumes digests produced by the caller; it does not scan
SQLite/PostgreSQL tables itself. Required-table lists must be configured before
parity evaluation. These controls do not yet intercept every domain write or
automatically reverse writes after cutover. No domain has been frozen or cut
over by this change.


The cutover control plane also exposes an audited rollback transition. It permits cutover to rollback only while the configured rollback window is still open; it does not itself restore application traffic or replay data.


## Agent inter-role message read integration

Task-scoped Agent message listing now reads from the PostgreSQL Agent repository when PostgreSQL is configured. It preserves per-task sequence pagination and the existing response envelope. Global cross-task pagination still uses the SQLite rowid cursor and remains on the SQLite compatibility path until a stable global append-order key is added to PostgreSQL; message publication and producer evidence attestation also remain on the SQLite writer path.


## Opt-in User-domain HTTP read/archive integration

Workspace conversation listing, conversation detail/message reads, archive listing, archive/restore, and personal archive deletion can use PostgreSQL when `CRAI_POSTGRES_USER_READS=1` (also accepts true/yes/on) and PostgreSQL is configured. The default remains SQLite to prevent an empty or partially imported PostgreSQL schema from silently hiding existing conversations. Operators must complete User-domain import and parity verification before enabling this flag. Conversation save and personal conversation delete remain on SQLite because evidence execution links and the project lifecycle lock still need a single-store transaction design; this change does not claim full User-domain cutover.


## Opt-in Agent publication and User save writes

`CRAI_POSTGRES_AGENT_WRITES=1` routes Agent inter-role message publication to PostgreSQL. The dispatch lease is locked and fenced in the same transaction as sequence allocation, message insertion, and all verified producer evidence attestations. Existing evidence file hashing/path verification still runs before the transaction using the project's configured filesystem root. Existing message types are mapped to the PostgreSQL contract (`task`→`request`, `result`→`response`, `evidence`→`finding`, `delegation`→`handoff`, `status`→`status`).

`CRAI_POSTGRES_USER_WRITES=1` routes conversation saves without Evidence Envelope metadata through the PostgreSQL atomic conversation save. Saves carrying Evidence Envelope metadata remain on the SQLite Writer path because cross-domain QueryExecution/RetrievalRun links have not yet been migrated atomically. These flags are opt-in and require prior data import/parity; they do not perform migration or traffic-wide cutover.


Agent publication now also inserts an idempotent `agent.message_published` event into `agent.agent_outbox` inside the same PostgreSQL transaction as the message and producer attestations. The event is pending durable delivery; this does not claim that every downstream consumer has been moved to PostgreSQL or that outbox delivery is operationally enabled end-to-end.


The opt-in User save path now supports Evidence Envelope links as well: conversation/messages and their QueryExecution/RetrievalRun `message_id` links are committed in one PostgreSQL transaction. The handler validates that both execution identifiers are present together and only permits linked envelopes on assistant messages. This removes the prior limitation that PostgreSQL saves were available only when no Evidence Envelope was attached. It still requires the corresponding evidence records to have been imported into PostgreSQL before enabling the write flag.


## Knowledge acquisition write integration

`CRAI_POSTGRES_KNOWLEDGE_WRITES=1` routes the source-acquisition persistence transaction to PostgreSQL after the immutable archive file has been durably written. The transaction resolves canonical source identity, inserts or reuses the content-addressed source version, records predecessor lineage, completes the associated research request/candidate, and emits `knowledge.source_acquired` to the runtime outbox. The filesystem archive remains outside the SQL transaction by design: if PostgreSQL persistence fails, the content-addressed archive is an orphan candidate for later reconciliation, not a partially committed database row. The legacy SQLite path remains the default when the flag is absent.

## Domain checksum generation

`pg_generate_domain_table_checksums` aggregates the immutable per-batch SHA-256 digests produced by the reviewed importer, verifies every batch is committed/validated and source/target digests match, checks batch row totals against completed import counters, then records a deterministic table digest. These are ledger-derived digests of actual row readbacks, not a fresh full-table scan. The function fails closed on missing batches, incomplete imports, mismatches, or empty domains. Runtime invocation and complete six-domain inventory are still pending; no checksum was generated against the user's live databases in this change.


## Agent message storage selection hardening

When `CRAI_POSTGRES_AGENT_WRITES=1`, Agent message publication now fails with `503 Service Unavailable` if the PostgreSQL pool is not configured; it no longer silently falls through to SQLite. Agent message reads use the same storage-selection flag. PostgreSQL message listing requires a task-scoped `task_id`/`after_sequence` cursor because the current PostgreSQL schema does not preserve SQLite's global `rowid` cursor semantics. Requests without a task scope are rejected rather than returning potentially stale SQLite data. The legacy SQLite path remains available when the flag is unset.

Knowledge acquisition now emits `knowledge.source_acquired` only when a new source-version row is inserted. Re-acquiring identical content reuses the existing version and does not create duplicate downstream outbox work. Research request/candidate state updates remain part of the same PostgreSQL transaction.


## Agent cancellation persistence primitive

Migration `0030_agent_cancel_fence.sql` adds a durable cancellation-request timestamp to PostgreSQL Agent runs. `pg_request_agent_run_cancel` locks the run row, rejects non-running runs, records the request, fences active task dispatches, and writes an idempotent `agent.run.cancel_requested` event in one transaction. This is a repository primitive only: the Agent execution loop still reads SQLite cancellation state, so the HTTP cancellation route must not select this PostgreSQL path until worker polling, resume/recovery, and parity are switched together. The migration is not applied to any live database by this change.


## PostgreSQL Agent stale-run recovery primitive

Migration `0031_agent_stale_recovery_index.sql` adds a partial index for bounded stale-run scans. `pg_recover_stale_agent_runs` selects stale running rows using `FOR UPDATE SKIP LOCKED`, marks each run failed without replaying actions/checkpoints, expires its active dispatch leases, and emits an idempotent `agent.run.stale_recovered` event in the same transaction. This primitive is not yet wired to the HTTP recovery route or the execution worker. The current worker and resume path still use SQLite state; switching only the route would create split-brain recovery semantics and is intentionally not enabled.


## Outbox lease fencing and delivery quorum

Migration `0032_domain_outbox_lease_fencing.sql` adds `required_consumer_count` (default 1 for existing events) and a monotonic `lease_generation`. Claim increments and returns the generation. ACK and NACK now require the exact generation, preventing a stale worker using a reused worker name from acknowledging or releasing a later lease. ACK validates an unexpired lease, records the consumer idempotently, and completes only after the configured delivery quorum is met. The repository API signature changed accordingly; any future consumer must pass the generation returned by claim. No outbox consumer is claimed to be wired merely by this repository change.


## Knowledge Research Request HTTP integration

When `CRAI_POSTGRES_KNOWLEDGE_WRITES=1`, the research-request create/list and candidate-list HTTP handlers now use the PostgreSQL Knowledge pool. Create validates the request scope JSON before insertion; list endpoints use deterministic ordering and bounded limits. If PostgreSQL is enabled but unavailable, handlers return 503 instead of silently reading/writing SQLite. The legacy SQLite path remains the default when the flag is unset. This is limited to request/candidate metadata APIs: the search, extraction, refresh workers and their status transitions still require separate integration and parity verification.


## Knowledge claim HTTP integration

When `CRAI_POSTGRES_KNOWLEDGE_WRITES=1`, create/list Knowledge Claim handlers now read the extracted artifact and source-version digest from PostgreSQL, enforce the same exact-substring evidence quote check against the selected section, and persist/list claim metadata in `knowledge.claims`. Claim creation remains `unverified`; this route does not imply independent evidence validation. SQLite remains the default when the flag is unset. Structured-artifact generation and extraction artifact persistence are still separate migration tasks, so this handler requires the referenced extracted artifact to already exist in PostgreSQL.


## Knowledge extraction and structured artifact persistence

When `CRAI_POSTGRES_KNOWLEDGE_WRITES=1`, extraction now loads source-version metadata from PostgreSQL and persists the extracted artifact plus its per-section term-frequency index in one PostgreSQL transaction. Structured-knowledge generation reads its source artifact from PostgreSQL, retains exact-quote evidence validation, then persists the structured artifact, its term index, and generated unverified claims in one transaction. Artifact content SHA-256 is recomputed and checked before persistence. Claim status remains `unverified`; exact quote matching is not independent validation. The acquisition archive bytes remain on the configured filesystem and are not copied into PostgreSQL. The legacy SQLite path remains the default when the flag is unset.


The extraction handler's PostgreSQL branch also resolves source-version metadata from `knowledge.source_versions` before reading the validated archive path and commits the extracted artifact and term-frequency index atomically. Archive bytes remain filesystem-backed.


## Knowledge refresh lease foundation

Migration `0033_knowledge_refresh_leases.sql` adds owner, expiry, and monotonically increasing lease generation to refresh schedules. `pg_claim_due_knowledge_refresh_sources` claims due schedules atomically with `FOR UPDATE SKIP LOCKED`; `pg_finish_knowledge_refresh_lease` accepts completion/failure only from the exact, still-unexpired lease generation and applies bounded retry backoff. This is repository/schema groundwork only: the HTTP schedule handlers and background scheduler still need to be switched to these fenced operations before PostgreSQL refresh execution is considered integrated.


## PostgreSQL Knowledge refresh scheduler integration

With `CRAI_POSTGRES_KNOWLEDGE_WRITES=1`, the background refresh scheduler now claims one due schedule at a time through the PostgreSQL fenced-lease repository, waits for disk-pressure backoff, runs the refresh against `knowledge.sources`, and finishes the exact lease generation. A stale/expired lease cannot update schedule completion. The worker uses a one-hour lease and processes one item per polling iteration so claimed work is not queued behind other claims. Schedule create/list/delete HTTP handlers now use the PostgreSQL Knowledge pool in PostgreSQL mode; the list response also exposes lease owner, expiry, and generation for operational visibility. SQLite remains the default when the flag is unset.


## Knowledge refresh lease heartbeat and stale-worker fencing

The PostgreSQL scheduler now runs each refresh in a Tokio task while the scheduler loop renews its lease every 20 minutes with a one-hour extension. Renewal is conditional on source ID, worker identity, generation, enabled state, and an unexpired current lease. If renewal reports that the lease was lost, or renewal fails, the scheduler aborts the refresh task rather than allowing a stale worker to continue. Completion still requires the same owner/generation and an unexpired lease. This reduces accidental duplicate refresh execution during long-running acquisitions; it is not a transactional guarantee across external fetches or artifact writes, so refresh acquisition must remain idempotent.


## Knowledge acquisition concurrency and retry safety

PostgreSQL acquisition now serializes first-writer creation for each canonical URL with a transaction-scoped advisory lock. This closes the no-existing-row race where two concurrent acquisitions could both choose different source IDs. The metadata transaction resolves and returns the canonical persisted source ID, so the API response no longer reports a losing request's provisional ID. Source-version uniqueness on `(source_id, content_sha256)` continues to make repeated content acquisition idempotent, and the acquisition outbox event is emitted only when a new source version is inserted. Archive files are immutable and content-addressed; a metadata transaction failure can still leave an unreferenced archive file, which requires a separate reconciliation/garbage-collection process.


## Knowledge archive inventory and orphan handling

When PostgreSQL is configured, startup now performs a read-only inventory of the Knowledge acquisition archive against distinct `archive_relative_path` values referenced by complete `knowledge.source_versions` rows. It reports referenced files that are missing and unreferenced `.bin` files under `sources/<source-id>/`, including the aggregate unreferenced byte count. Path validation rejects absolute paths, traversal components, and paths outside the supported archive layout; symlink entries are ignored. The scan does not delete, move, or quarantine files. Unreferenced files are only candidates because a concurrent acquisition may have written an archive before its metadata transaction commits. A later cleanup worker must use an age/grace threshold, re-check references transactionally, and quarantine before permanent deletion.

The existing acquisition event is written to `runtime.outbox_events`, while the lease-fenced consumer API operates on `runtime.domain_outbox`. These are separate queues. A Knowledge-to-Elasticsearch consumer is not considered integrated until event production and consumer delivery share one explicit contract and idempotency key; the current change deliberately does not claim that delivery is active.


## Knowledge acquisition event producer migration

New Knowledge source-version acquisitions now enqueue `knowledge.source_acquired` directly into `runtime.domain_outbox` in the same PostgreSQL transaction as the source and source-version metadata. The event uses a stable idempotency key derived from the persisted source ID and persisted version ID, and records the source acquisition revision. This aligns Knowledge event production with the lease-fenced domain outbox repository (`pg_claim_domain_outbox` / `pg_ack_domain_outbox` / `pg_nack_domain_outbox`) instead of writing only to the legacy `runtime.outbox_events` queue. This is producer integration only: no Knowledge consumer is registered or acknowledged by this change, and Elasticsearch projection delivery remains pending until a concrete consumer handler and its idempotent side effect are implemented.


## Knowledge domain outbox Elasticsearch consumer

A dedicated Knowledge outbox worker now claims `knowledge` events from `runtime.domain_outbox` with a 120-second lease and a bounded batch. For `knowledge.source_acquired`, it writes a durable projection to the shared Elasticsearch Documents index using the source-version ID as the deterministic Elasticsearch document ID. Re-delivery after an ACK/network failure therefore overwrites the same document rather than creating duplicates. The worker records a SHA-256 result digest through the lease-generation-fenced ACK API; projection failures and unsupported event types are NACKed and follow the existing exponential retry/dead-letter policy. If Elasticsearch is disabled, the projection fails and the event is not acknowledged. This consumer projects source/version metadata and the canonical URL; it does not copy archived source bytes or extracted artifacts into Elasticsearch. Runtime verification and failure-injection tests remain required.

The Knowledge Outbox worker also periodically sweeps expired events whose retry budgets are exhausted into dead-letter state. The acquisition event payload carries source title, publisher, domain, document type, canonical URL, content digest, archive path, and acquisition timestamp so the Elasticsearch projection is useful for source discovery without reading archive bytes in the consumer. Elasticsearch indexing uses `refresh=wait_for`; the worker only ACKs after the indexed document is visible.


## Agent inter-message outbox integration

Agent inter-message publication now inserts `agent.message_published` into the shared `runtime.domain_outbox` inside the same PostgreSQL transaction that validates the dispatch lease, allocates the per-task sequence, persists the message, and records producer evidence attestations. The stable idempotency key is based on the message ID. The Agent domain consumer projects the message into the Elasticsearch Agent Results index using the message ID as deterministic document ID, waits for visibility, records a SHA-256 delivery digest, and ACKs with the exact lease generation. Failures NACK through the shared retry/dead-letter policy. This integrates the PostgreSQL Agent message publication path; it does not imply that all SQLite-backed Agent run lifecycle writes or every Agent worker have been migrated to PostgreSQL.


## Atomic Agent run bootstrap repository

The PostgreSQL Agent repository now exposes an atomic run-bootstrap operation that inserts the Agent run row, its initial execution-state row, and an `agent.run.started` event into `runtime.domain_outbox` in one PostgreSQL transaction. It rejects mismatched run/project identities, non-running initial states, negative stage budgets/cursors, and deadlines preceding stage start. The Agent Elasticsearch consumer handles this lifecycle event with a deterministic `agent-run-<run_id>` document ID and ACKs only after Elasticsearch visibility, using the same lease-fenced digest path as message events. This closes an atomicity gap in the PostgreSQL repository primitives, but the existing SQLite-backed Agent execution entrypoint has not yet been switched to call this operation; application traffic remains on the existing path pending full dependency parity and cutover gates.


## Agent checkpoint recovery and finalization primitives

The Agent PostgreSQL repository now exposes deterministic checkpoint reads ordered by action round and action index, with bounded result limits and optional round filtering. It also exposes `pg_finalize_agent_run`, which accepts only supported terminal states, updates only a currently running run, and writes the terminal `agent.run.finalized` event to the shared domain outbox in the same transaction. The consumer projects the terminal snapshot over the deterministic Agent Run Elasticsearch document and ACKs after visibility. These repository and projection primitives do not yet switch the SQLite-backed Agent execution/finalization call sites; no application traffic cutover is implied.


## Atomic Agent action checkpoint progression and projection

`pg_save_agent_checkpoint` now commits the checkpoint row, the run's compact action/result snapshot, the round status derived from the persisted checkpoint count, the execution-state round/index/revision, and an `agent.action_checkpointed` event in one PostgreSQL transaction. A duplicate checkpoint at the same run/round/index is accepted only when action type and JSON payload match; conflicting replay is rejected. The event is consumed by the Agent outbox worker and projected into the Elasticsearch Agent Results index under a deterministic checkpoint document ID, with ACK only after `refresh=wait_for` visibility. This provides a durable checkpoint event path, but the SQLite Agent action execution call site and resume reader have not yet been switched to PostgreSQL; that remains a separate cutover task.


## Agent round-plan persistence and resume read model

The PostgreSQL Agent repository now has `pg_save_agent_round_plan`, which validates the round/action budget, locks the running Agent Run, rejects a conflicting replay for an existing round, persists the round plan, updates the run's action snapshot and execution-state cursor, and emits `agent.round_planned` in the same transaction. The Agent outbox consumer projects the plan into Elasticsearch under a deterministic run/round document ID and ACKs after visibility. `pg_load_agent_resume_state` reads the persisted execution cursor together with ordered checkpoints as a single resume read model. These are PostgreSQL primitives only: the current SQLite Agent writer call sites and restart/resume orchestration have not yet been switched to these APIs, so no Agent runtime cutover is claimed.


## Agent second-round repair-plan extension

The Agent PostgreSQL repository now exposes `pg_append_agent_round_two_actions`. It locks the running run and completed second-round row, validates the persisted action count and total action budget, appends repair actions without rewriting existing checkpoint rows, resets the round to `planned`, updates the execution cursor to the first newly appended action, and emits a fresh `agent.round_planned` event in the same PostgreSQL transaction. The event uses a deterministic extension idempotency key based on the resulting action count. This is a repository capability only: the existing SQLite-backed `append_round_two_actions_queued` call site has not been switched, because its dispatch-lease validation remains in SQLite and a split-store write would not be atomic. A safe handler migration must move or validate the dispatch lease in the same authoritative store before enabling this path.


## PostgreSQL dispatch-lease fencing for Agent DAG writes

Agent round-plan creation, second-round repair extension, and action-checkpoint persistence now accept the dispatch request payload and validate its task dispatch ID, project/run/task identity, lease owner, lease epoch, running status, and unexpired lease against `agent.agent_task_dispatches` inside the same PostgreSQL transaction as the DAG mutation. Task-scoped mutations fail closed when task identity is present but dispatch identity is incomplete. Non-task-scoped runs remain supported. This is a fenced PostgreSQL repository boundary; existing SQLite writer call sites still invoke the SQLite lease guard and have not yet been switched. Dispatch claim/renew/release lifecycle ownership and resume orchestration still need end-to-end migration before enabling PostgreSQL Agent traffic.


## Agent dispatch-to-run binding and lease transition hardening

The PostgreSQL dispatch repository now provides `pg_bind_agent_dispatch_run`, a write-once binding operation that associates an existing claimed/running dispatch with an Agent Run only when project/task identity, lease owner, lease epoch, active status, and expiry all match. Repeating the same binding is idempotent; attempting to rebind the dispatch to a different run is rejected. The Agent Run must already exist in the same project. `pg_transition_agent_dispatch` now rejects invalid lease epochs and attempts to renew a running lease to an expiry at or before the current timestamp. A task dispatch must be bound to its Agent Run before it can pass the PostgreSQL DAG mutation lease guard. Existing SQLite dispatch orchestration is not yet switched to these PostgreSQL methods; this change adds repository support and does not enable traffic cutover.


## Atomic dispatch claim with Agent Run identity

Added `pg_claim_agent_task_dispatch_for_run` for callers that already have a running Agent Run. It locks the project task row to serialize claims, verifies that the Agent Run belongs to the same project and is running, expires stale active dispatches, computes the next monotonic lease epoch, and inserts the claimed dispatch with `agent_run_id` populated in the same transaction. This avoids the prior gap where a claim created without a run association could not satisfy the PostgreSQL DAG mutation lease guard. The existing unbound claim API remains for compatibility and must not be used for task-scoped DAG writes until `pg_bind_agent_dispatch_run` succeeds. No existing SQLite call sites have been redirected and no runtime cutover is implied.


## PostgreSQL Agent dispatch lease renewal and expiry sweep

Added `pg_renew_agent_dispatch_lease`, which renews only a currently running, unexpired dispatch whose project, owner, and lease epoch match. The requested expiry must be in the future and strictly extend the current expiry; stale owners and non-monotonic renewals return `false`. Added `pg_expire_agent_dispatch_leases`, a bounded expiry sweep that selects expired claimed/running dispatches with `FOR UPDATE SKIP LOCKED`, transitions each to `expired`, and writes an idempotent `agent.dispatch.expired` event to the runtime outbox in the same transaction. This provides repository primitives only. The existing SQLite-backed renewal and recovery worker call sites are not yet redirected, and this expiry sweep must not be scheduled until its PostgreSQL pool and worker ownership are explicitly configured.


## PostgreSQL stale Agent Run recovery parity improvements

`pg_recover_stale_agent_runs` now locks a bounded set of stale runs using PostgreSQL's valid `LIMIT ... FOR UPDATE SKIP LOCKED` clause and rechecks the stale predicate when transitioning each run. In the same transaction it marks active dispatches failed, increments each lease epoch to fence former owners, applies the bounded exponential retry delay (30 seconds doubling to a 900-second cap), marks associated in-progress project tasks failed, and writes idempotent dispatch- and run-level outbox events. Completed action checkpoints remain untouched and no automatic replay occurs. The PostgreSQL schema currently has no `agent_execution_spans` table equivalent to the SQLite `agent_execution_spans`; span finalization is therefore intentionally not fabricated in this repository method and remains a separate parity blocker. The SQLite HTTP recovery handler still invokes the SQLite writer; no runtime cutover is claimed.


## PostgreSQL Agent execution span persistence

Migration `0034_agent_execution_spans.sql` adds the durable PostgreSQL span table and indexes for dispatch history, active spans, and run history. `pg_start_agent_execution_span` inserts only when the referenced dispatch matches project/task, owner, epoch, active status, expiry, and optional run identity. `pg_finish_agent_execution_span` finalizes only a running span under the original dispatch fencing identity. Stale-run recovery now marks all running spans for the recovered run as `interrupted`, records end time/duration, and sets `stale_agent_run_recovery` in the same transaction as run/dispatch/task changes and outbox events. Existing Agent orchestration and HTTP recovery call sites still use SQLite; these PostgreSQL APIs are not yet connected to the worker lifecycle. Migration 0034 must be applied by the normal migration runner before using these APIs.


## Agent span startup contract and finalizer correction

The PostgreSQL startup verifier now requires migration version 34 and explicitly checks for `agent.agent_execution_spans` and `agent.agent_task_dispatches` before opening domain pools. This prevents a deployment from starting with an Agent repository API whose backing tables are absent. The execution-span finalizer's SQL placeholder now references the supplied end timestamp consistently and binds only the parameters used by the statement, avoiding an unused positional parameter in the prepared query. These changes strengthen startup fail-closed behavior; they do not switch the existing SQLite Agent worker.


## Stale Agent Recovery HTTP handler routing

The project-scoped stale recovery endpoint now selects the PostgreSQL repository when `CRAI_POSTGRES_URL` has configured domain pools, using the Agent pool and the same one-hour execution window plus five-minute recovery grace as the SQLite path. When PostgreSQL is not configured, the endpoint retains the existing serialized SQLite writer fallback. The response includes `storage_backend` so operators can verify which persistence path handled the request. This switches the recovery HTTP handler only; Agent dispatch, run creation, checkpoint, round-plan, and message write paths remain on SQLite and must be migrated as a coordinated lifecycle before full Agent cutover.


## Stale recovery outbox projection support

The Agent Elasticsearch outbox consumer now recognizes `agent.run.stale_recovered` and projects the terminal run snapshot through the existing idempotent `project_agent_run_finalized` operation. Previously this recovery event would be rejected as unsupported and retried until dead-lettering. The consumer still uses the event lease generation for ACK/NACK fencing. Dispatch-level `agent.dispatch.stale_failed` projection remains unsupported and is intentionally not acknowledged as successful; a dedicated dispatch document projection is still required.


## Agent dispatch outbox projection

Added an idempotent Elasticsearch projection for Agent dispatch lifecycle events. The Agent outbox consumer now handles `agent.dispatch.stale_failed` and `agent.dispatch.expired` by upserting a stable `agent-dispatch-{dispatch_id}` document containing project/task/run identity, lease epoch, retry time, and recovery/expiry timestamps. This closes the prior unsupported-event dead-letter path for these two dispatch lifecycle events. The projection remains an Elasticsearch read-model operation; PostgreSQL remains the durable source for the outbox event.


## User conversation read/delete parity

The PostgreSQL-backed conversation detail response now returns each message's persisted `created_at` timestamp instead of a null placeholder. `PgMessage` and `pg_list_messages` expose the timestamp from `user_domain.messages`. The personal conversation DELETE handler now routes to `pg_delete_personal_conversation` when PostgreSQL User reads are enabled, matching the existing PostgreSQL list/get/archive/restore/delete-archive routing and preserving the personal-only deletion guard. Project-owned conversations remain protected by the repository predicate. The User Save path remains separately controlled by `CRAI_POSTGRES_USER_WRITES`; deployments must coordinate read/write flags only after parity is verified.


## User-domain write/read feature-flag separation

Mutating conversation endpoints now use `CRAI_POSTGRES_USER_WRITES` rather than the read-routing flag: personal conversation delete, archive, archive restore, and archive delete. This prevents a split-brain case where conversation save writes to PostgreSQL while archive/delete operations silently continue mutating the SQLite source because `CRAI_POSTGRES_USER_READS` is still disabled. Read-only list/detail endpoints continue to use `CRAI_POSTGRES_USER_READS`. Both flags remain explicit and independent so operators can validate PostgreSQL reads before enabling them, while all writes consistently target one selected authority.


## Agent stale-recovery authority flag

The stale Agent recovery HTTP handler now uses PostgreSQL only when `CRAI_POSTGRES_AGENT_WRITES` is explicitly enabled. Previously, merely configuring `CRAI_POSTGRES_URL` routed recovery to PostgreSQL even while Agent workers continued writing runs to SQLite, which could leave SQLite stale runs unrecovered. With the flag disabled, the handler uses the existing serialized SQLite recovery path. With the flag enabled but no PostgreSQL pools, it fails with `503 Service Unavailable` rather than silently falling back across authorities. This is a routing safety correction, not full Agent Worker cutover; run creation, checkpoints, round plans, and span lifecycle still require coordinated migration.


## Startup validation for PostgreSQL routing flags

Backend startup now rejects enabled PostgreSQL User read/write, Agent write, or Knowledge write routing flags when PostgreSQL is not configured and the domain pools have not been initialized. This is a fail-closed configuration guard: a typo or missing `CRAI_POSTGRES_URL` can no longer leave an operator believing a PostgreSQL route is active while the endpoint silently uses SQLite. The guard does not assert data parity and does not enable any routing flag automatically.


## Operator-facing domain parity report

Added `pg_domain_parity_report(pool, domain, source_revision)`. It returns every recorded table checksum with source/target row counts, source/target digests, and source/imported revisions, plus the required-table count and explicit missing-required-table list. `verified` is true only when at least one table is recorded, every recorded table matches the requested revision and digest/count equality, and every configured required table is present. This is a read-only diagnostic over the existing import-ledger-derived checksums; it does not claim to recalculate hashes from live SQLite and PostgreSQL table contents. The existing freeze/cutover gates remain authoritative and must only be used after a real source freeze and final import reconciliation.


## Atomic Agent run creation from a fenced dispatch lease

Added `pg_create_agent_run_with_dispatch`. It creates the Agent run and initial execution-state row, consumes the exact claimed dispatch lease (dispatch ID, project, task, parent execution, owner, lease epoch, and unexpired timestamp), extends the lease to the run deadline plus the existing recovery grace, and enqueues `agent.run.started` in one PostgreSQL transaction. A stale/reassigned lease returns a conflict and transaction rollback removes the tentative run/state rows. The outbox payload carries dispatch/task/lease identity for downstream projections. This is a repository-level atomic primitive; the existing HTTP/Worker create path is still SQLite-backed and has not yet been switched to call it. Do not enable Agent PostgreSQL write routing on the strength of this primitive alone.


## Agent Run creation call-site routing

The `create_agent_run_queued` orchestration helper now checks `CRAI_POSTGRES_AGENT_WRITES`. When enabled it converts the existing validated `CreateAgentRunCommand` into PostgreSQL `PgAgentRun` and `PgAgentExecutionState` records and calls the atomic PostgreSQL creation primitive. Dispatch-backed starts use `pg_create_agent_run_with_dispatch`, so Run, execution state, fenced dispatch binding, and `agent.run.started` outbox event commit together. Non-dispatch starts use `pg_create_agent_run_with_execution_state` so Run, state, and start event remain atomic. When the flag is disabled, the existing serialized SQLite writer path is unchanged. Invalid JSON or missing PostgreSQL pools fail the operation rather than silently falling back. This routes the initial Run creation call site only; subsequent checkpoint, execution-state updates, role-state writes, resume reads, and finalization still need coordinated PostgreSQL routing before the Agent Worker is fully cut over.


## Agent action checkpoint Worker routing

The action checkpoint orchestration helper now honors `CRAI_POSTGRES_AGENT_WRITES`. In PostgreSQL mode it serializes the current action, compact result, accumulated actions/results, derives the action-round stage budget, and calls `pg_save_agent_checkpoint` with the request payload for dispatch lease fencing. The PostgreSQL transaction persists the checkpoint, updates the Agent Run snapshot, advances round status and execution-state progress, and writes `agent.action_checkpointed` to the outbox. The worker call site now passes the configured PostgreSQL pools. With the flag disabled the serialized SQLite writer path remains unchanged. The PostgreSQL repository progress update now also persists `current_stage`, stage budget, stage start, and deadline, matching the SQLite checkpoint path. Round-progress completion, resume/read, role-state writes, cancellation and finalization are still separate lifecycle paths and are not represented as fully migrated.


## Agent round-progress Worker routing

Added `pg_update_agent_round_progress` and routed the Agent round-progress helper through it when `CRAI_POSTGRES_AGENT_WRITES` is enabled. The PostgreSQL transaction fences the operation against the current dispatch lease, updates the persisted round status, and advances execution-state round/index when the round remains in progress. Missing round/state rows or invalid indices fail the operation; the SQLite serialized writer remains the disabled-flag fallback. This complements action checkpoint persistence but does not yet migrate stage transitions, resume reads, role-state writes, cancellation, and finalization.


## Agent execution-stage transition routing

Added `pg_set_agent_execution_stage` and routed the stage-transition helper through PostgreSQL when `CRAI_POSTGRES_AGENT_WRITES` is enabled. Task-scoped transitions are fenced by the persisted dispatch lease through the shared PostgreSQL lease guard. The transaction initializes missing execution-state rows only for an existing project/run identity, then updates stage, round/index reset semantics, stage budget, start/deadline timestamps, and revision. The three Agent execution/resume call sites pass PostgreSQL pools; SQLite writer remains the disabled-flag path. This does not migrate the Agent read/resume data path: completed checkpoint discovery and execution-state reads still need PostgreSQL routing, and role-state/finalization/cancellation remain separate.


## Execution-state stage update fail-closed correction

The PostgreSQL stage transition no longer synthesizes a missing execution-state row with an empty plan document. A PostgreSQL Agent run must already have its initial execution state from the atomic Run creation transaction; if that invariant is violated, the stage update now fails rather than creating a structurally incomplete state record. This keeps resume and stage transitions fail-closed and makes missing initialization visible for recovery instead of silently fabricating a placeholder plan.


## Agent execution-budget read routing

Added `pg_agent_execution_stage_budget_remaining`, which calculates the effective deadline from the persisted PostgreSQL execution-state deadline and the Agent Run global duration cap. The execution-budget helpers now select this read path whenever `CRAI_POSTGRES_AGENT_WRITES=1`; action-round execution and model-follow-up budget checks pass the PostgreSQL pools through. With the flag disabled, the existing SQLite query remains in use. This closes a split-authority hazard where stage transitions/checkpoints could be written to PostgreSQL while subsequent budget enforcement still consulted stale SQLite state. Agent cancellation probes and resume checkpoint discovery remain separate read paths and are not claimed as migrated here.


## Agent cancellation authority routing

The Agent cancellation endpoint now calls `pg_request_agent_run_cancel` when `CRAI_POSTGRES_AGENT_WRITES=1`; cancellation requests update the PostgreSQL Agent Run, fence active task dispatches, and emit the cancellation outbox event in one transaction. Worker cancellation probes now read `cancel_requested_at_unix` from the same PostgreSQL authority under that flag, including model-follow-up and action-loop checks. The legacy SQLite probe remains available for SQLite mode and existing isolated test paths. This avoids a PostgreSQL-write/SQLite-cancel-read split that could otherwise allow cancelled work to continue. Finalization still needs to be routed through PostgreSQL for the lifecycle to be fully coherent.


## Agent resume checkpoint read routing

The resumable action-round executor now loads completed action indices from `pg_list_agent_checkpoints` when `CRAI_POSTGRES_AGENT_WRITES=1`, using the PostgreSQL Agent pool and deterministic action-round ordering. The legacy SQLite checkpoint query remains the disabled-flag path. This aligns the resume skip/replay decision with the same PostgreSQL checkpoint store used by action writes; it does not yet migrate all resume metadata, run snapshots, role-state history, or finalization reads/writes.


## Agent finalization Worker routing

`finalize_agent_run` now selects `pg_finalize_agent_run` under `CRAI_POSTGRES_AGENT_WRITES=1`. The PostgreSQL transaction locks the running Run, honors cancellation as a terminal failed/cancelled result, validates the exact dispatch lease owner/epoch/expiry when task-scoped, updates the Run snapshot and terminal execution stage, updates dispatch state, and writes `agent.run.finalized` to the outbox. The Worker wrapper retains the deterministic completion-gate check before invoking PostgreSQL and preserves the SQLite writer path when the flag is disabled. This closes the normal Run finalization route, but task completion judgement/audit parity for dispatched tasks still needs explicit integration before declaring full Agent lifecycle parity.


## Agent Role State Worker routing

Run-level Agent role-state writes now use `pg_save_agent_role_state` when `CRAI_POSTGRES_AGENT_WRITES=1`. Task-scoped role-state writes use `pg_save_fenced_agent_task_role_state`, preserving dispatch ID, task ID, lease owner and lease epoch fencing while atomically updating run-level and task-level role state. The normal specialist-role persistence call sites now pass the configured PostgreSQL pools; SQLite writer behavior remains the disabled-flag path. Role-state reads used to build specialist context and resume history still require PostgreSQL routing, and this does not yet claim complete Agent Worker parity.


## Agent specialist context read routing

With `CRAI_POSTGRES_AGENT_WRITES=1`, same-run specialist context now reads run-level role states from `agent.agent_run_role_states` and task-scoped role states from `agent.agent_task_role_states`. The existing exclusion rules for the current role/stage/cycle and Reviewer/Tester peer isolation are retained, with bounded deterministic retrieval. The SQLite path remains the default when PostgreSQL Agent routing is disabled. Shared task workspace context is not yet included in this PostgreSQL-only branch; that context still needs a PostgreSQL project-task read path before claiming full role-context parity.


## Agent Run list HTTP routing

`list_runs` now reads Agent Runs, checkpoint/round counts, resume availability, repair-attempt count, cancellation state, and execution progress from the PostgreSQL Agent schema when `CRAI_POSTGRES_AGENT_WRITES=1`. It fails closed with 503 if the selected PostgreSQL pool is unavailable. The SQLite query remains the default when the flag is unset. Run detail and several auxiliary Agent read paths still need equivalent routing; this is not full Agent HTTP parity.


## Knowledge acquisition read-handler routing

When `CRAI_POSTGRES_KNOWLEDGE_WRITES=1`, the source-version list, source list, and structured-artifact list HTTP handlers now read from `knowledge.sources`, `knowledge.source_versions`, `knowledge.artifacts`, and `knowledge.claims`. Source-version artifact counts and unverified-claim counts are computed in PostgreSQL. The handlers fail closed if the PostgreSQL Knowledge pool is unavailable; the SQLite path remains active when routing is disabled. This covers these read endpoints only: acquisition, extraction, structuring, diff, and scheduled refresh workers still require complete PostgreSQL transaction and filesystem lifecycle parity before Knowledge cutover.


## Agent Run detail HTTP routing

With `CRAI_POSTGRES_AGENT_WRITES=1`, the Agent Run detail endpoint reads the run snapshot, run/task role-state history, latest task dispatch, execution state, action rounds, checkpoints, repair-attempt count, and patch-batch ledger from the PostgreSQL Agent schema. Action/result payloads use the existing response compaction helpers. Repair-attempt presence is derived from the PostgreSQL repair ledger rather than assuming a legacy boolean column exists. The SQLite detail path remains active when the routing flag is disabled. Full repair strategy state and shared task workspace artifacts remain separate parity work.


## Knowledge extraction and version-diff read routing

The structured-knowledge endpoint now reads its extracted-text artifact and source-version digest from PostgreSQL when `CRAI_POSTGRES_KNOWLEDGE_WRITES=1`, matching the existing PostgreSQL structured-artifact/claim write path. The source-version diff endpoint also selects its two latest extracted artifacts from PostgreSQL, ordered by acquisition timestamp and stable version ID. SQLite remains the default when the Knowledge routing flag is disabled. Model execution and evidence-quote validation are unchanged; this change only aligns the input read store with the selected PostgreSQL write store.


## Knowledge artifact evaluation routing

The acquisition evaluation endpoint now reads extracted artifacts and persists evaluation reports in `knowledge.acquisition_evaluations` when `CRAI_POSTGRES_KNOWLEDGE_WRITES=1`. The report is parsed to JSONB before insertion and remains keyed by its generated evaluation ID. The SQLite read/write path remains active when the flag is disabled. This closes another Knowledge read/write split for evaluation, but claim review and the remaining evidence-validation lifecycle still need equivalent PostgreSQL routing.


## Knowledge claim review routing

The claim-review endpoint now reads claim text, evidence reference, and extracted source artifact from PostgreSQL when `CRAI_POSTGRES_KNOWLEDGE_WRITES=1`. After the existing exact-quote source check and advisory model review, it persists the review in `knowledge.claim_reviews`. The review remains advisory and does not promote claim validation status. SQLite remains the selected path when the flag is disabled. This moves the review record to PostgreSQL but does not yet implement independent human approval or cross-domain Evidence attestations.


## Evidence repository lifecycle primitives

Added PostgreSQL primitives for QueryExecution creation with fencing-token ownership, lease heartbeat, atomic RetrievalRun/channel-hit/fallback persistence with the `planned` to `retrieved` transition, fenced completion, and transactional linking of QueryExecution/RetrievalRun to an existing User message. Migration 0035 adds database-generated IDs for retrieval child rows while preserving existing imported IDs. These are repository capabilities, not yet an HTTP/runtime cutover: the live request flow and lease guard still use the SQLite writer unless a complete PostgreSQL-aware guard is integrated. Do not enable an Evidence cutover based on these primitives alone.


## Evidence ownership and interrupted-request recovery primitive

Evidence QueryExecution creation now serializes acquisition by execution ID with a PostgreSQL transaction-scoped advisory lock before allocating the next fencing token. This closes the absent-row race where concurrent first creators could otherwise calculate the same token. Added `pg_fail_query_execution`, which records an interrupted request as failed only when backend instance, owner instance, fencing token, and active status still match. These primitives are not yet wired into the live HTTP request guard; SQLite remains the active request lifecycle until the PostgreSQL-aware heartbeat/Drop guard is integrated and the complete request path is routed atomically.


## Evidence Chat request lifecycle routing

Added a PostgreSQL-backed variant of `QueryExecutionGuard`: it heartbeats the Evidence pool every 15 seconds, stops on fencing loss, and records an interrupted request as failed through the matching owner/token on Drop. The Chat retrieval flow now selects PostgreSQL QueryExecution creation, RetrievalRun persistence, and QueryExecution completion when `CRAI_POSTGRES_EVIDENCE_WRITES=1`; the existing SQLite path remains selected otherwise. PostgreSQL pool absence fails closed with 503. This flag is independent of `CRAI_POSTGRES_AGENT_WRITES` and `CRAI_POSTGRES_KNOWLEDGE_WRITES`.

Remaining Evidence parity: the message-link operation is not yet called from the User message persistence transaction, and request cancellation/recovery plus outbox delivery still need end-to-end integration. Do not treat enabling this flag as a complete Evidence cutover until those links and cross-domain invariants are handled.


## Outbox expired-lease fencing hardening

`pg_nack_domain_outbox` now requires the exact claimed lease to remain unexpired in addition to matching worker ID and lease generation. A delayed worker can no longer release or dead-letter an event after its lease has expired; a subsequent worker may reclaim it under a new generation. The outbox claim/ack/nack primitives still need a live consumer and domain-specific idempotent handlers before this constitutes operational outbox integration.


## Outbox consumer payload validation

The existing Agent and Knowledge Outbox consumers now validate event-specific required identifiers before invoking Elasticsearch projection methods. Knowledge source events require non-empty `source_id` and `source_version_id`. Agent events require the corresponding non-empty message/run/dispatch/checkpoint identifier; round-plan events additionally require a positive `action_round`. Unknown event types and malformed payloads are rejected and NACKed instead of being projected under empty identifiers. This is input-contract hardening, not proof of end-to-end delivery or Elasticsearch idempotency; consumer retry and projection behavior still require runtime verification.


## Live PostgreSQL content checksum

Added `pg_live_table_content_checksum`, which streams the current target table rows in explicit primary-key order, serializes each row through PostgreSQL JSONB canonical text, and computes a SHA-256 digest with length-prefixed row boundaries. It validates the schema allowlist and requested key columns against `information_schema`. Unlike the existing import-batch ledger checksum, this digest reads the live PostgreSQL table and can detect target drift after import. It is a target-side primitive only: source SQLite checksum collection and a paired comparison are still required before Domain Parity can be marked verified.


## Live SQLite source checksum primitive

Added `database::sqlite_live_table_content_checksum` to read a live SQLite source table, validate the requested ordered primary-key columns against `pragma_table_info`, stream the rows in deterministic key order, normalize each JSON row through `serde_json`, and calculate a SHA-256 digest with the same row-boundary framing identifier as the PostgreSQL live checksum. This is a source-side primitive, not an automatic six-domain parity runner. Before comparing arbitrary tables, validate SQLite/ PostgreSQL type normalization for BLOB/bytea, floating-point, timestamp, and JSON columns; tables with unsupported or semantically transformed types must fail closed rather than be declared matching. The function is not wired to cutover gates yet.


## Paired live SQLite/PostgreSQL parity comparison

Added `pg_compare_and_record_live_table_checksum`, which reads the current SQLite source and PostgreSQL target table, computes both row-count/SHA-256 values, and records the pair in `runtime.domain_table_checksums`. Both sides now use the same versioned digest header, target schema/table/ordered primary-key identity, compact `serde_json` row normalization, and length-prefixed row boundaries. The SQLite checksum function now requires the target schema so its identity matches PostgreSQL. The comparison records mismatches rather than treating them as success; callers must inspect `source_row_count == target_row_count` and digest equality, then invoke the domain parity gate only after all required tables have been compared at the same revision.

This is a callable per-table comparison primitive, not yet a six-domain automated inventory runner. It assumes SQLite and PostgreSQL row JSON values have equivalent representations; BLOB/bytea, timestamp/time-zone, floating-point, generated columns, and transformed import tables require explicit mapping or exclusion before a production parity claim. No cutover gate is automatically opened by this helper.

The paired comparison also checks that the SQLite source and PostgreSQL target expose the same column-name set before hashing. Missing or extra columns fail closed with `CHECKSUM_COLUMN_PARITY_FAILED`; a digest match is never recorded for a structurally different table.


## Reviewed-inventory live Domain Parity runner

Added `pg_compare_live_domain_tables` and the `PgLiveParityTable` inventory contract. The caller supplies the explicit table/ordered-PK inventory for a domain and the matching SQLite split pool; the runner validates the domain-to-PostgreSQL-schema mapping, rejects duplicate table entries, compares live source/target counts and digests, records each result, and invokes the domain parity gate only when all supplied tables match. It returns per-table diagnostics and the final gate result. A checksum ledger write that is rejected because its revision is stale now fails the comparison instead of being silently treated as recorded.

The runner intentionally does not guess SQLite file placement or table mappings. Operators must supply a reviewed inventory that covers every `required_tables` entry configured for that domain. Domain parity remains false if any required table is missing or any checksum differs. This is not yet a six-domain unattended scheduler or proof of production parity; type normalization and table inventory completeness remain deployment-specific prerequisites.


## Configured Domain Parity inventory runner

Added `pg_compare_configured_live_domain`. It loads the domain's reviewed `required_tables` list from `runtime.domain_cutover_requirements`, rejects missing/empty/duplicate inventories, discovers each source table's ordered primary-key columns from SQLite `pragma_table_info`, and invokes the live per-table comparison runner using the domain's fixed PostgreSQL schema mapping. Tables without a discoverable primary key fail closed. This removes the need for callers to hand-build a table/PK array for every run while retaining an explicit approved inventory; it does not auto-approve every SQLite table or infer which split SQLite pool belongs to each domain.


## Primary-key structure parity hardening

Live SQLite/PostgreSQL table comparison now verifies the ordered primary-key definition on both sides before computing content digests. SQLite's declared PK order must match the requested checksum key list, and PostgreSQL's `PRIMARY KEY` constraint columns are read from `information_schema.key_column_usage` in ordinal order and compared to the SQLite definition. Missing, extra, or reordered PK columns fail closed. This prevents a digest comparison from passing when the target table has a different identity/uniqueness contract, even if its visible column names happen to match.


## SQLite BLOB checksum normalization

The SQLite live checksum query now converts BLOB values to the PostgreSQL `bytea` JSON representation (`\\x` followed by lowercase/uppercase-insensitive hex digits) before constructing JSON rows. This avoids SQLite JSON1 rejecting raw BLOB values and aligns byte payload representation with PostgreSQL JSONB serialization. This normalization applies to the checksum view only; it does not transform stored data. Timestamp and floating-point cross-engine normalization still require explicit policy and validation before production parity.


## Checksum type-contract fail-closed validation

The paired live checksum comparison now reads SQLite declared column types and PostgreSQL `udt_name` values before hashing. It only accepts explicit compatible pairs: SQLite INTEGER affinity to PostgreSQL int2/int4/int8, TEXT/CHAR/CLOB (and undeclared SQLite columns) to text/varchar/bpchar, REAL/FLOAT/DOUBLE to float8, BLOB to bytea, and BOOL to bool. Unsupported mappings such as SQLite DATETIME/NUMERIC or PostgreSQL timestamp/numeric/json types fail with `CHECKSUM_TYPE_NORMALIZATION_UNSUPPORTED` instead of producing a potentially misleading digest comparison. This is intentionally conservative: timestamp and numeric normalization are not claimed complete, and tables using those types need a reviewed canonical mapping before parity can pass.


## PostgreSQL domain write-freeze enforcement

Migration `0036_domain_write_freeze_enforcement.sql` adds a database-level BEFORE INSERT/UPDATE/DELETE guard to every existing application table in `user_domain`, `agent`, `runtime`, `evidence`, `knowledge`, and `telemetry`. When the corresponding `runtime.domain_migration_state.status` is `frozen` or `rollback`, writes fail with SQLSTATE `55000` and `CRAI_DOMAIN_WRITES_FROZEN`. The control-plane tables (migration state, audit, checksum ledger, requirements, and outbox delivery/control tables) remain writable so operators can record parity, cutover, and rollback actions.

This enforces the PostgreSQL side of the freeze and prevents application code from bypassing the state gate with direct SQL. It does not freeze SQLite writers: SQLite source-write admission must still be enforced in the application/SQLite transaction path before a real cutover. `cutover` deliberately permits PostgreSQL writes because PostgreSQL becomes authoritative after approval; `rollback` blocks PostgreSQL application writes while traffic is returned to the source. The migration installs triggers on tables present when it runs; any future domain table creation must install the same trigger or be covered by a migration update. No freeze was activated against a live database as part of this code change.


## Freeze barrier against in-flight PostgreSQL writes

Migration `0037_freeze_waits_for_inflight_writes.sql` replaces the domain write guard's migration-state lookup with `SELECT ... FOR SHARE`. Each application DML transaction now retains a shared lock on its domain state row until commit/rollback. The operator's freeze transition updates that same row and therefore waits for already-admitted writes to finish; after the freeze commits, subsequent DML observes `frozen` and is rejected. This closes the race where a write could pass the state check before freeze and commit after the freeze operation reported success. The freeze still must be coordinated with SQLite admission and final source/target parity; this migration has not been applied to a live database.


## TRUNCATE protection and startup guard-coverage verification

Migration `0038_guard_truncate_and_verify_coverage.sql` closes a PostgreSQL write-freeze bypass: row-level INSERT/UPDATE/DELETE triggers do not execute for `TRUNCATE`. A statement-level `BEFORE TRUNCATE` trigger now checks the same domain migration state under `FOR SHARE` and rejects truncation while frozen or rolling back. The migration also exposes `runtime.domain_write_guard_coverage()` to enumerate application tables and report row-trigger and truncate-trigger coverage.

Backend startup now requires migration version 38 and fails closed if any existing application table in the six domain schemas lacks either guard. This detects tables added after the guard-installation migration instead of silently running with an unprotected table. It does not automatically attach triggers to tables created after startup; a schema migration that adds a domain table must also install both guards or restart will fail on the next startup. This check is a PostgreSQL safeguard only and does not implement SQLite write admission freeze.


## Outbox lease renewal and sequential-claim safety

Added `pg_renew_domain_outbox_lease`, which extends an event lease only when the event is still unexpired and the worker ID plus lease generation match. Agent and Knowledge consumers now renew the active event lease every 30 seconds while Elasticsearch projection is running, and stop the heartbeat after projection completes. Both consumers claim one event per batch rather than claiming 16/32 events and processing them sequentially; this prevents later events in a claimed batch from expiring while waiting behind a slow earlier projection. ACK/NACK continue to require the exact lease owner/generation. This improves long-running projection safety but does not establish exactly-once delivery: projections must remain idempotent, and runtime delivery still needs operational verification.


## Freeze-time guard coverage revalidation

`pg_freeze_domain_writes` now independently checks `runtime.domain_write_guard_coverage()` for the requested domain immediately before opening the freeze transaction. If any application table lacks either its row-level DML guard or statement-level TRUNCATE guard, the freeze request fails with the missing-table count instead of changing migration state. This supplements startup validation and prevents a stale process or later schema change from silently bypassing the guard at the moment of freeze. SQLite write admission remains a separate unresolved requirement.


## SQLite writer admission freeze and drain primitive

`SqliteWriteQueue` now has a serialized admission barrier. `freeze_admission(reason)` takes the admission mutex, waits for callers already entering the durable writer journal to finish admission, then rejects all subsequent queue submissions. `freeze_and_drain(reason, timeout)` freezes admission, polls `crai_write_requests` until all admitted requests leave `queued`, and performs a WAL TRUNCATE checkpoint. If the drain times out, admission deliberately remains frozen and the error reports the outstanding queued count; callers must not silently resume writes. `resume_admission(reason)` is provided for an explicitly coordinated rollback/resume path and refuses to reopen after shutdown begins.

This is a per-process, per-queue primitive. It is not yet wired to `pg_freeze_domain_writes`, does not stop direct SQL writes that bypass `SqliteWriteQueue`, and does not coordinate multiple CRAI backend instances. Therefore it is not yet a complete distributed SQLite Write Freeze or production cutover barrier. User and Agent queues must both be frozen and drained by a future coordinator, and every direct SQLite transaction path must participate in the same admission gate before claiming global freeze safety.


## Two-queue SQLite freeze coordinator

Added `SqliteDomainWriteFreeze`, a coordinator over the User and Agent `SqliteWriteQueue` instances, plus a serializable `SqliteDomainFreezeReport`. It closes both admission gates before draining either queue, then drains/checkpoints both queues under one overall timeout budget. If either drain fails, the coordinator does not reopen either queue; this is intentionally fail-closed. `resume_for_rollback` reopens both queues and re-freezes User if Agent resume fails, avoiding a split admission state. The coordinator reports each queue's acceptance state and WAL checkpoint counters.

The coordinator is a reusable primitive and is not yet wired into a privileged operational endpoint or distributed backend-instance barrier. `lock_transaction()` and direct SQLx transactions can still bypass the queue admission gate, so this must not be described as a global SQLite freeze. Full freeze still requires routing every direct write through a shared gate or adding transaction-level enforcement, plus cross-instance coordination and PostgreSQL cutover-state orchestration.


## Agent project-root read routing

`agent_execution::project_root` now reads the registered project root from `agent.projects` when `CRAI_POSTGRES_AGENT_WRITES` is enabled, and does not fall back to SQLite if the PostgreSQL pool or lookup is unavailable. The legacy SQLite query remains only when the Agent PostgreSQL routing flag is disabled. This is a small, explicit Agent worker read-path migration; it does not complete Agent Worker conversion because semantic scan, asset-job, task, and other Agent reads/writes still contain SQLite call sites. The flag is currently a staged routing switch, not a global PostgreSQL-only mode.

## Target storage architecture clarification

The intended end state is PostgreSQL as the only transactional database. SQLite freeze/drain code exists solely as a one-time migration barrier: freeze source writes, drain admitted writes, perform final import/checksum, then cut traffic over. It is not an intended permanent runtime dependency. SQLite crates, pools, writer queues, and fallback branches must only be removed after all domain handlers/workers and startup initialization have been moved to PostgreSQL and the final parity/rollback gates are satisfied. Removing them earlier would silently break still-unmigrated subsystems or risk data loss.


## Agent semantic workspace read APIs routed to PostgreSQL

The Agent semantic workspace query path now supports PostgreSQL routing under `CRAI_POSTGRES_AGENT_WRITES`: latest scan selection reads `agent.workspace_scan_runs` joined to `agent.projects`, symbol search reads `agent.workspace_semantic_files`, architecture inspection reads the scan metadata and semantic file snapshot, and symbol-impact analysis reads the same PostgreSQL semantic index. The existing project-root canonicalization guard remains in place. PostgreSQL mode fails closed when its pool or queries are unavailable; it does not fall back to SQLite. SQLite query paths remain only for the staged legacy mode.

## User conversation save project ownership source corrected

When `CRAI_POSTGRES_USER_WRITES` is enabled, `workspace::save_conversation` now validates project ownership against `agent.projects` through the PostgreSQL Agent pool instead of querying the SQLite `projects` table. Missing PostgreSQL storage returns 503 rather than silently falling through to the SQLite writer. The conversation and Evidence link writes remain in `pg_save_conversation_with_evidence`'s single User-pool transaction, preserving atomic message/Evidence linkage. This closes a cross-store validation split in the User Save API.

## PostgreSQL routing startup contract

The startup routing-flag validation now includes `CRAI_POSTGRES_EVIDENCE_WRITES`, so enabling the Evidence Chat PostgreSQL path without a configured PostgreSQL foundation fails at startup rather than waiting for the first request to return 503.


## Agent Run Detail PostgreSQL schema mismatch corrected

The PostgreSQL `get_run` endpoint no longer selects the legacy `agent_runs.repair_attempted` column, which is not part of the PostgreSQL Agent schema. It derives the response boolean from the already-selected `agent_run_repair_attempts` count (`repair_attempt_count > 0`). This prevents the PostgreSQL detail route from failing with an undefined-column error and keeps the response contract consistent with the durable repair-attempt ledger.


## Knowledge web research API PostgreSQL persistence

`search_knowledge_sources` now uses the PostgreSQL Knowledge pool when `CRAI_POSTGRES_KNOWLEDGE_WRITES` is enabled. Research-request transitions (`pending` to `searching`, then `completed` or `failed`) use the fenced PostgreSQL repository method, and discovered candidates are persisted through `pg_upsert_knowledge_research_candidate`. Candidate IDs are re-read by `(research_request_id, canonical_url)` from PostgreSQL. The PostgreSQL path fails closed when storage is unavailable and does not invoke the SQLite writer. The legacy SQLite path remains for staged migration mode until all deployments and data have been cut over.


## PostgreSQL Navigation catalog foundation and status API

Migration 0039 adds agent.navigation_source_catalog, a rebuildable locator/metadata projection with JSONB metadata and project/source-kind indexes. PostgreSQL startup now requires migration version 39 and verifies the table exists. The Knowledge index status API reads item and chunk counts from this PostgreSQL catalog whenever CRAI_POSTGRES_KNOWLEDGE_WRITES is enabled; missing PostgreSQL storage or query errors are returned rather than hidden as zero counts. The SQLite status query remains only in staged legacy mode. This migration does not yet move the full Navigation catalog synchronization writer or all Navigation search/resolve APIs; those remain explicit conversion work.


## PostgreSQL Knowledge Navigation synchronization

The Knowledge pipeline's Navigation reconciliation now selects the PostgreSQL path when CRAI_POSTGRES_KNOWLEDGE_WRITES is enabled. The PostgreSQL repository reads the active immutable Generation manifest, validates each document's relative artifact locator and file existence, upserts Knowledge Item locator metadata in a single transaction, and removes stale generation locators. The manual Navigation sync endpoint and both pipeline activation paths (new generation and reused active generation) use this repository. This is intentionally the Knowledge Item projection only: Workspace, Project, Asset, Agent, and other Navigation source adapters and the Navigation search/resolve query engine still require separate PostgreSQL implementations before the SQLite Navigation module can be removed.


## PostgreSQL Navigation trace persistence

Migration 0040 adds durable `agent.navigation_traces` and `agent.navigation_query_links` tables with project/execution indexes and the domain write-freeze plus TRUNCATE guards. Navigation search and workspace semantic search now persist trace, optional QueryExecution link, and source locator projections in a single Agent PostgreSQL transaction when `CRAI_POSTGRES_KNOWLEDGE_WRITES` is enabled. The legacy single-writer path remains for staged SQLite mode. Startup requires migration 40 and verifies both trace tables.


## PostgreSQL Navigation Resolve API

The Navigation Resolve API now selects PostgreSQL-backed resolution when CRAI_POSTGRES_KNOWLEDGE_WRITES is enabled. Implemented source kinds are `conversation` (user_domain.messages/conversations), `agent_run` (agent.agent_runs), `knowledge_item`, and `knowledge_chunk` (PostgreSQL Navigation catalog metadata plus the validated immutable generation artifact). Project scope is applied in SQL for conversation and Agent run records, and Knowledge locators are checked against the requested generation and expected relative artifact path. Unsupported source kinds fail closed with HTTP 503 in PostgreSQL mode instead of silently reading the legacy SQLite databases. Project, cognitive-memory, workspace, asset, and archive resolvers still need PostgreSQL domain repositories and are not considered migrated.


## PostgreSQL Cognitive Memory read path

Migration 0041 adds agent.cognitive_memory_nodes with the same hierarchy node fields used by the SQLite projection, supporting indexes, and write-freeze/TRUNCATE guards. Navigation Search and Resolve read Cognitive Memory nodes from PostgreSQL when CRAI_POSTGRES_KNOWLEDGE_WRITES is enabled. This is read-path migration only: Cognitive Memory consolidation and projection writers are not yet switched to PostgreSQL, so this source is not fully cut over until writer parity and data import/checksum are implemented.


## Additional PostgreSQL Navigation search adapters

Navigation Search now reads Agent Run rows from `agent.agent_runs` and Knowledge Item locators from `agent.navigation_source_catalog` when CRAI_POSTGRES_KNOWLEDGE_WRITES is enabled. Project ID is applied directly in the Agent Run SQL predicate. These paths no longer query the corresponding SQLite tables in PostgreSQL mode. Agent Run display titles are intentionally blank in this path because the project-name lookup still depends on the legacy project catalog; project catalog migration remains outstanding. Knowledge chunk ranking, Workspace, Asset, Project, archive search, and QueryExecution/working-memory side effects still have SQLite dependencies and are not represented as fully migrated.


## PostgreSQL Project Navigation adapter

Navigation Search and Resolve now read the Project catalog from `agent.projects` in PostgreSQL mode. The Search adapter applies the requested Project ID and text predicates in SQL; Resolve retrieves the same Project metadata from PostgreSQL. The generic SQLite contract import remains responsible for provisioning this catalog, so this does not constitute a standalone Project-domain write migration. Project CRUD writers and full Project parity/cutover are still outstanding.


## PostgreSQL Asset Project Resolve adapter

Migration 0042 adds agent.asset_projects with a target-project/name index and domain write-freeze/TRUNCATE guards. Navigation Resolve now uses this PostgreSQL projection when CRAI_POSTGRES_KNOWLEDGE_WRITES is enabled, with target Project scoping applied in SQL. This is a read projection only: Asset Project CRUD, asset jobs/agents/artifacts, and the projection synchronization/import/checksum process are still outstanding; do not remove the SQLite Asset subsystem yet.


## PostgreSQL Asset Project listing adapter

Migration 0043 extends the Asset Project projection with timestamps and adds Asset Agent plus game-project directory metadata tables. Asset Project List now joins these PostgreSQL tables in PostgreSQL mode and preserves the existing online/offline/revoked status calculation. Agent enrollment, pairing, heartbeat, directory writes, jobs, artifacts, and their data import/checksum are still not fully migrated; this listing adapter alone is not an Asset subsystem cutover.


## PostgreSQL Asset Agent authentication foundation

Migration 0044 adds agent.asset_pairing_codes with expiry/consumption fields, a project lookup index, and domain write-freeze/TRUNCATE guards. Asset Project authorization lookup and Agent token authentication/last-seen refresh now use PostgreSQL in PostgreSQL mode. Pairing-code issuance and Agent enrollment remain to be switched; enrollment must be migrated transactionally before PostgreSQL mode can support new Agent enrollment.


## PostgreSQL pairing-code issuance and enrollment safety

Pairing-code issuance now writes to agent.asset_pairing_codes in PostgreSQL mode, with the existing SQLite writer retained only in SQLite mode. Agent enrollment still uses a SQLite writer task whose BEGIN IMMEDIATE transaction atomically consumes a pairing code and inserts the Agent. Until an equivalent PostgreSQL transaction is implemented, enrollment explicitly returns HTTP 503 in PostgreSQL mode rather than silently mutating SQLite. Existing agents can authenticate and refresh last-seen state through PostgreSQL.


## PostgreSQL Asset Agent enrollment and directory command foundation

Asset Agent enrollment now consumes a valid, unconsumed pairing code and inserts the Agent/token hash inside one PostgreSQL transaction in PostgreSQL mode. The SQLite writer task remains the SQLite-mode path. Migration 0045 adds the PostgreSQL Agent command queue with pending/claim/result lifecycle fields and guards. Directory registration requests now insert commands into the PostgreSQL queue in PostgreSQL mode and select only recently active paired Agents. Command polling/claim/ack handlers and job dispatch/lease still require migration before the Agent command plane is fully cut over.


## PostgreSQL Asset Agent command claim and completion

Migration 0046 adds the Asset Directory table and guards. Agent command polling now performs stale-claim recovery and atomic `FOR UPDATE SKIP LOCKED` claiming in PostgreSQL, incrementing claim_epoch. Command completion validates agent/project/claim epoch and writes directory or game-project directory results plus command status in one PostgreSQL transaction. Promotion completion remains fail-closed because its audit/event/conversation side effects span domains and have not yet been moved into one PostgreSQL transaction. Job dispatch and artifact storage remain outstanding.


## PostgreSQL Asset Job read model

Migration 0047 adds PostgreSQL Asset Jobs, Artifact metadata, and Promotions tables with relational constraints, queue indexes, and write-freeze/TRUNCATE guards. The Asset Job list endpoint reads its job page, artifact metadata, and promotion summary from PostgreSQL in PostgreSQL mode. Job creation, approval, dispatch, worker result, and artifact byte publication remain separate migration work and are not implied by this read-path conversion.


## PostgreSQL Asset Job creation

Migration 0048 adds the Asset conversation-message table. In PostgreSQL mode, Asset Job creation now validates the PostgreSQL directory and source-artifact prerequisites, then inserts the job, its initial user conversation message, and an `asset.job.created` runtime outbox event in one transaction. The outbox event is the durable cross-domain notification boundary; it does not claim that downstream audit/ledger projections have already consumed it. SQLite writer remains active only in SQLite mode. Approval, priority, cancellation, dispatch, worker result and artifact bytes remain outstanding.


## PostgreSQL Asset Job approval

In PostgreSQL mode, explicit approval now performs the `awaiting_approval` to `queued` transition and inserts an `asset.job.approved` runtime outbox event in the same transaction. Duplicate or stale approvals return a conflict. The response deliberately reports `audit_recorded: false`: downstream audit/ledger projection is not claimed as synchronously complete. SQLite mode retains the existing writer transaction. Priority updates, cancellation, dispatch/lease, and worker result are still pending.
