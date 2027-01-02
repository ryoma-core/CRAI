# PostgreSQL User, Evidence, and Runtime telemetry operator import

This is an explicit, one-shot maintenance operation. It imports the SQLite User domain (including Cold Archive catalog rows when all three source tables exist) and Evidence history into the configured PostgreSQL database, then runs identity/count and content parity checks. It does not delete or modify SQLite source rows and does not enable PostgreSQL write routing.

## Preconditions

1. Stop the normal CRAI Backend service and ensure no other process writes to the configured User SQLite database. The import uses a stable read transaction per domain, but User, Evidence, and Runtime telemetry are imported in separate transactions; source writes must therefore be quiesced for the entire operation.
2. Back up the SQLite User database and the PostgreSQL database.
3. Confirm `CRAI_POSTGRES_URL` points to the intended PostgreSQL database and the configured role can access the `user_domain` and `evidence` schemas.
4. Keep all `CRAI_POSTGRES_USER_WRITES`, `CRAI_POSTGRES_AGENT_WRITES`, `CRAI_POSTGRES_EVIDENCE_WRITES`, and `CRAI_POSTGRES_KNOWLEDGE_WRITES` flags disabled.
5. Do not delete, rename, or modify SQLite database files.

## Run

Run the existing `crai-backend` executable directly in the maintenance window with its normal environment and data paths, adding these two one-shot variables:

PowerShell:

```powershell
$env:CRAI_POSTGRES_IMPORT_USER_EVIDENCE = "1"
$env:CRAI_POSTGRES_IMPORT_CONFIRM = "IMPORT_USER_EVIDENCE_FROM_SQLITE"

# Invoke the existing CRAI Backend executable directly.
# Replace this path with the exact executable path used by the installed service.
& "C:\PATH\TO\crai-backend.exe"

$LASTEXITCODE
Remove-Item Env:CRAI_POSTGRES_IMPORT_USER_EVIDENCE
Remove-Item Env:CRAI_POSTGRES_IMPORT_CONFIRM
```

The executable exits after import and parity verification. It does not start HTTP listeners or background workers in this mode. A non-zero exit code means the operation failed; inspect the emitted error and do not enable PostgreSQL write routing.

## Success criteria

The process must print import counts and successful parity results for:
- User conversations, messages, and attachments (full row-payload parity).
- Evidence query executions and retrieval runs (full parent payload parity).
- Evidence retrieval channel hits and fallbacks (full child payload parity).
- Cold Archive catalog content, when the source catalog tables exist.

The User-domain verifier compares full row payloads for conversations, messages, and attachments, including ownership references, content, Evidence Envelope JSON, metadata, sequence numbers, and normalized timestamps. Cold Archive catalog content is verified separately when its source tables exist.

## After the operation

Do not enable any `CRAI_POSTGRES_*_WRITES` flag solely because the import command exited successfully. Review every parity line, retain the SQLite source and backups, and complete the remaining User payload parity, Knowledge/Runtime/Telemetry cutover checks, and rollback rehearsal first.

## Runtime telemetry import

The same one-shot operator mode also imports historical native Runtime telemetry from the Agent SQLite database into PostgreSQL `telemetry.native_runtime_telemetry` and `telemetry.native_moe_layer_telemetry`. The importer preserves sample and layer IDs, rejects identity collisions, checks each sample's declared layer count, and runs inside a PostgreSQL transaction. The operator mode compares source and target sample counts, then verifies every telemetry sample and per-layer payload field-by-field.

The parity check covers the stored telemetry sample and layer columns, but it does not establish full Agent/Runtime domain cutover readiness. Keep SQLite as the rollback source and do not enable Runtime/Agent PostgreSQL write routing based on this check alone. The remaining Agent, Knowledge, and Runtime domain imports still depend on reviewed table contracts and successful execution of the full reviewed-table workflow.


## Full reviewed-table import (Agent, Knowledge, Runtime, and remaining domains)

A separate offline mode imports every SQLite table that already has all of the following recorded in PostgreSQL:

- reviewed ownership and an approved `copy` or `rebuild` import mode;
- a non-cyclic dependency order;
- a registered migration run tied to the current source schema fingerprint;
- an approved and applied target DDL;
- a resumable per-batch import ledger.

The mode is intentionally separate from the User/Evidence/Telemetry one-shot workflow. It processes both the User and Agent SQLite source databases, routing each reviewed table to its registered PostgreSQL target schema. Tables without a complete reviewed contract are skipped and remain blocked in the coverage report. Coverage also checks whether each registered target table actually exists in its approved PostgreSQL schema; missing target DDL is reported as `target_ddl_not_applied` before the import loop is entered. The report includes the registered target schema/table so an operator can resolve the exact missing mapping. It does not infer table ownership or create/approve DDL.

PowerShell example (replace the executable path with the installed binary path):

```powershell
$env:CRAI_POSTGRES_IMPORT_ALL_REVIEWED = "1"
$env:CRAI_POSTGRES_IMPORT_CONFIRM = "IMPORT_ALL_REVIEWED_SQLITE_TABLES"
$env:CRAI_POSTGRES_IMPORT_BATCH_SIZE = "250"

# Ensure every CRAI_POSTGRES_*_WRITES flag is disabled and stop all
# CRAI processes that can write to either SQLite source database.
& "C:\\PATH\\TO\\crai-backend.exe"
```

The operation is resumable from its durable per-table batch ledger. A table is only finalized after structural, foreign-key, and import-ledger validation. The mode does not enable PostgreSQL write routing and does not modify or delete SQLite.

This import mode is not a domain cutover approval. After import, configure and run the reviewed live-domain checksum/parity inventory for each domain. Do not freeze or cut over a domain until every required table has matching live source/target content digests and the rollback window has been operationally verified.

## Reviewed mapped live-content parity

After the reviewed import has completed, run the separate mapped parity mode. Unlike the legacy same-name comparison path, this mode reads the exact `source_table`, `target_schema`, and `target_table` registered in the current-fingerprint `runtime.migration_table_runs` records. The source and target column sets and primary-key definitions must currently match; unsupported type transformations fail closed. A successful result compares complete row payloads using a shared target-identity SHA-256 format.

This is a read-only comparison of SQLite source data plus checksum metadata writes in PostgreSQL. It does not freeze writes, enable routing, or approve cutover.

PowerShell example:

```powershell
$env:CRAI_POSTGRES_VERIFY_MAPPED_PARITY = "1"
$env:CRAI_POSTGRES_PARITY_CONFIRM = "VERIFY_REVIEWED_SQLITE_POSTGRES_MAPPINGS"
$env:CRAI_POSTGRES_PARITY_SOURCE_INSTANCE = "crai-maintenance-host"
# Use a positive revision that is greater than the previous parity run.
$env:CRAI_POSTGRES_PARITY_SOURCE_REVISION = "1"

# Ensure all CRAI_POSTGRES_*_WRITES flags are disabled and stop all
# CRAI processes that can write to either SQLite source database.
& "C:\\PATH\\TO\\crai-backend.exe"

$LASTEXITCODE
Remove-Item Env:CRAI_POSTGRES_VERIFY_MAPPED_PARITY
Remove-Item Env:CRAI_POSTGRES_PARITY_CONFIRM
Remove-Item Env:CRAI_POSTGRES_PARITY_SOURCE_INSTANCE
Remove-Item Env:CRAI_POSTGRES_PARITY_SOURCE_REVISION
```

Use a new, strictly increasing `CRAI_POSTGRES_PARITY_SOURCE_REVISION` for each later snapshot. Reusing or lowering a revision is rejected by the checksum recorder. Both SQLite databases are inventoried immediately before comparison; every reviewed mapping tied to the current source schema fingerprint must have a completed import run. The mode exits on an incomplete run, missing table, unsupported schema/type/primary-key mapping, or content mismatch.

A matching mapped checksum is necessary but not sufficient for domain cutover. Domain required-table inventories must still be configured and checked, domain-level parity must be verified, cross-domain recovery/outbox behavior must be rehearsed, and rollback must be validated before any freeze or cutover operation. Domain parity now requires exact set equality between the configured required-table inventory and recorded table checksums: missing tables, unexpected checksum tables, duplicate/blank requirement entries, or a missing/empty requirement inventory fail closed. Mapped parity also refuses to run while any source table is blocked or any reviewed import is not completed.

### Outbox cutover preflight

Before any domain cutover, run the explicit read-only preflight with all PostgreSQL domain write-routing flags disabled:

```powershell
$env:CRAI_POSTGRES_OUTBOX_CUTOVER_PREFLIGHT = "1"
$env:CRAI_POSTGRES_OUTBOX_CUTOVER_CONFIRM = "PREFLIGHT_CRAI_OUTBOX_CUTOVER"

& "C:\\PATH\\TO\\crai-backend.exe"

Remove-Item Env:CRAI_POSTGRES_OUTBOX_CUTOVER_PREFLIGHT
Remove-Item Env:CRAI_POSTGRES_OUTBOX_CUTOVER_CONFIRM
```

The preflight fails closed unless all seven outbox domains have zero pending and leased events, zero expired leases, zero retry-exhausted or dead-lettered events, and zero incomplete or unexpected consumer receipts. A pass is only an outbox readiness signal; it does not prove table parity, freeze a domain, enable PostgreSQL write routing, or perform cutover. Domain freeze and cutover approval now independently recheck outbox quiescence for the target domain; Agent cutover also checks the Asset outbox. Keep producers stopped or in a controlled maintenance window between preflight, freeze, and approval because this check is a readiness guard, not a cross-service distributed transaction. Run it in a controlled maintenance window because an active producer can enqueue new events immediately after the check.

Consumer replay safety: a repeated ACK for the same event/consumer is accepted only when its result digest matches the previously stored receipt. A different digest is rejected as a divergent replay and remains subject to lease expiry/retry investigation. This detects inconsistent replays; it does not make Elasticsearch and PostgreSQL a single atomic transaction. Projection handlers must continue to use deterministic document identity / idempotent upsert semantics.

## Cross-domain transactional outbox audit and recovery safety

The Runtime-owned `runtime.domain_outbox` is the durable cross-domain event handoff. Events must be enqueued in the same PostgreSQL transaction as their owning aggregate mutation. Consumers use lease generations, idempotency keys, delivery receipts, bounded retries, and operator-reviewed dead-letter requeue. The requeue API rejects blank event IDs, blank operator identities, blank reasons, actor identities over 256 bytes, and reasons over 4000 bytes before opening the recovery transaction. Requeue resets the retry counter and makes the event claimable immediately, so use it only after correcting the underlying failure and reviewing projection idempotency.

A multi-consumer acknowledgement must retain the current lease until the required consumer count has been reached. The acknowledgement path clears the lease only when the event becomes fully processed. Each event with `required_consumer_count > 0` must also have an explicit, immutable consumer identity contract in `runtime.domain_outbox_required_consumers`. For the currently implemented Agent, Knowledge, and Asset projection paths, `pg_enqueue_domain_outbox` now inserts the event and its single known projection-consumer identity in the same aggregate transaction: `crai-elasticsearch-agent-v1`, `crai-elasticsearch-knowledge-v1`, or `crai-elasticsearch-asset-v1`, respectively. Other domains retain a zero-consumer legacy contract until their concrete consumers are implemented. The explicit `pg_register_domain_outbox_consumers` API remains available for future multi-consumer producers. Registration is rejected if the count differs, identities are duplicated, or claiming has already begun. ACK is accepted only from a registered consumer, and completion counts only receipts belonging to that required set. Events with a missing or incomplete contract remain unprocessed and are surfaced by the health audit. Legacy events with `required_consumer_count = 0` retain their previous acknowledgement behavior.

The schema change is PostgreSQL migration **74** (`0074_domain_outbox_consumer_contracts.sql`). Startup's foundation check now requires migration version 74 and the new consumer-contract table. The three projection workers also reject events whose `schema_version` is not `1`; unsupported versions are NACKed rather than interpreted as the current payload shape. The read-only health audit now includes the Asset outbox domain.

A read-only operator audit is available:

```powershell
$env:CRAI_POSTGRES_OUTBOX_AUDIT = "1"
$env:CRAI_POSTGRES_OUTBOX_AUDIT_CONFIRM = "AUDIT_CRAI_DOMAIN_OUTBOX"

# Run with all CRAI_POSTGRES_*_WRITES flags disabled.
& "C:\\PATH\\TO\\crai-backend.exe"

Remove-Item Env:CRAI_POSTGRES_OUTBOX_AUDIT
Remove-Item Env:CRAI_POSTGRES_OUTBOX_AUDIT_CONFIRM
```

The audit reports pending, ready, leased, expired-lease, retry-exhausted, dead-lettered, processed, and incomplete-consumer-delivery counts for User, Agent, Runtime, Evidence, Knowledge, and Telemetry. It does not claim, retry, requeue, or otherwise mutate events. Any expired lease, exhausted event, or dead letter requires investigation before cutover.

Recovery remains deliberately conservative: expired leases can be reclaimed by the normal fenced claim path; exhausted events are dead-lettered; a dead-letter event can only be requeued through the explicit operator action with an actor and reason recorded in the cutover audit. Do not bulk-reset attempts or delete outbox rows to clear a backlog.

## Configure required cutover inventories from reviewed mappings

After inventory refresh and successful completion of every reviewed import, the operator can explicitly derive each domain's `required_tables` list from the registered target mappings. This avoids hand-maintained target table lists and never guesses ownership or names. The operation refuses to configure inventories if any reviewed `copy`/`rebuild` source table lacks a completed run for its current SQLite schema fingerprint, if target mappings collide, or if a domain is already frozen or cut over.

PowerShell example:

```powershell
$env:CRAI_POSTGRES_CONFIGURE_CUTOVER_REQUIREMENTS = "1"
$env:CRAI_POSTGRES_CUTOVER_REQUIREMENTS_CONFIRM = "CONFIGURE_REVIEWED_DOMAIN_CUTOVER_REQUIREMENTS"
$env:CRAI_POSTGRES_MINIMUM_ROLLBACK_SECONDS = "86400"

# Ensure all CRAI_POSTGRES_*_WRITES flags are disabled and stop
# processes that can write to either SQLite source database.
& "C:\\PATH\\TO\\crai-backend.exe"

$LASTEXITCODE
Remove-Item Env:CRAI_POSTGRES_CONFIGURE_CUTOVER_REQUIREMENTS
Remove-Item Env:CRAI_POSTGRES_CUTOVER_REQUIREMENTS_CONFIRM
Remove-Item Env:CRAI_POSTGRES_MINIMUM_ROLLBACK_SECONDS
```

The configured inventory contains target table names grouped by their approved target schema/domain. A successful configuration only records cutover prerequisites and the minimum rollback window. It does not establish content parity, freeze writes, enable PostgreSQL routing, or approve cutover.


### Navigation User/Evidence read routing

Navigation's conversation search now treats PostgreSQL User write routing as authoritative for reads as well: when either `CRAI_POSTGRES_USER_READS=1` or `CRAI_POSTGRES_USER_WRITES=1`, conversation search reads from `user_domain.messages` and `user_domain.conversations` instead of falling back to the SQLite User database. The source resolver applies the same independent User-domain routing, and Navigation's Working Memory existence checks use the same read-authority decision. Navigation's QueryExecution scope checks use the PostgreSQL Evidence pool whenever Evidence PostgreSQL routing is enabled. This prevents a split-brain read where writes have moved to PostgreSQL but Navigation still searches stale SQLite rows.

This is a routing correction, not proof that every Navigation source/API has completed migration. Workspace, Agent Run, Knowledge, Asset, and other Navigation source paths still require domain-by-domain verification and parity before SQLite can be retired.


### Navigation status and Agent arbitration analytics read routing

The Navigation status endpoint now reads its Navigation catalog, Knowledge item/chunk counts, and indexed-term/category coverage from PostgreSQL when PostgreSQL Navigation routing is enabled. It no longer consults the SQLite Navigation index-state tables in that mode. The existing SQLite status query remains only for the SQLite routing path.

Agent arbitration analytics are also routed by `CRAI_POSTGRES_AGENT_WRITES=1`: the longitudinal arbitration history reads Developer role-state JSON from `agent.agent_run_role_states`, and the project arbitration-quality endpoint reads human labels from `agent.agent_arbitration_labels`. These changes cover read paths only. Arbitration-label submission and its trusted cross-system ledger event still require a coordinated PostgreSQL write-path migration; do not enable a cutover on the strength of these read-path changes alone.


### Agent arbitration label PostgreSQL write routing

When `CRAI_POSTGRES_AGENT_WRITES=1`, arbitration-label submission now validates the Developer verdict from PostgreSQL Agent role-state storage and persists the human label in `agent.agent_arbitration_labels`. The label insert, `runtime.domain_outbox` event, and project audit record are committed in one Agent PostgreSQL transaction. The outbox event is idempotent on the label ID and is the durable cross-domain publication signal for this operation.

The SQLite route remains active when Agent PostgreSQL writes are disabled. This change does not move the legacy SQLite trusted-event ledger row into PostgreSQL `runtime.cross_system_events`; consumers should use the Agent domain outbox event for the PostgreSQL path. Do not claim full cross-system ledger parity or final cutover based on this change alone.


### Asset Agent revocation PostgreSQL write routing

With PostgreSQL Asset routing enabled, Agent revocation now updates the Agent status, releases its running jobs, fails pending/running commands, writes the project audit record when linked, and enqueues the `asset.agent.revoked` domain event in one Agent PostgreSQL transaction. The outbox idempotency key is scoped to the Agent ID and revocation timestamp. The SQLite Writer path remains in use when PostgreSQL Asset routing is disabled.

This PostgreSQL path publishes through the domain outbox; it does not itself append a row to the legacy SQLite `cross_system_events` ledger. Full cross-system ledger parity and consumer reconciliation remain separate cutover requirements.


### Asset promotion PostgreSQL write routing

With PostgreSQL Asset routing enabled, the promotion endpoint now reads the completed Job, linked Game Project, GLB artifact metadata, registered destination directory, and paired Agent state from PostgreSQL. It creates or retries the promotion row and inserts the `promote_asset` Agent command in one PostgreSQL transaction. The same transaction appends the project audit record and enqueues an idempotent Asset domain-outbox event. Existing completed promotions return an idempotent replay; an existing pending command is not duplicated; a failed promotion can be retried only when the GLB digest still matches.

The legacy SQLite Writer remains the path when PostgreSQL Asset routing is disabled. The Windows Agent must still claim and execute the queued command, and the completion/reporting path must be verified separately before considering Asset promotion fully migrated.


### Asset revision PostgreSQL write routing

With PostgreSQL Asset routing enabled, revision creation now reads the parent Job and source GLB metadata from PostgreSQL, applies the existing supported-job-type, artifact-size, output-manifest, optional Blender checkpoint, and global admission checks, then creates the revision Job and its user conversation message in one PostgreSQL transaction. Revision numbering is serialized by locking the owning Asset Project row. The transaction also records the linked project audit entry and enqueues the Asset domain-outbox event. New revisions remain `awaiting_approval`; no automatic execution or approval is performed.


### Asset transactional outbox consolidation

PostgreSQL-routed Asset Job creation, approval, cancellation, priority updates, conversation-message creation, artifact upload, and vision-report persistence now enqueue through `runtime.domain_outbox` in the same transaction as their owning data mutation. These paths no longer write the legacy `runtime.outbox_events` table. The Asset domain's required Elasticsearch consumer is registered by the shared outbox helper. This consolidates delivery and retry semantics, but does not by itself prove downstream consumer completion or legacy cross-system ledger projection parity.


### Asset lifecycle ledger parity

PostgreSQL Asset Agent revocation, Asset promotion creation/retry, and Asset revision creation now append their corresponding immutable event to `runtime.cross_system_events` in the same transaction as the domain mutation, project audit, and domain-outbox enqueue. Their PostgreSQL paths therefore publish both the durable cross-system ledger event and the downstream outbox event. This does not yet establish projection rebuild/replay parity for all historical SQLite ledger events or all other Asset event types.


### Outbox completed-delivery integrity gate

The PostgreSQL outbox health report now validates consumer-contract and delivery integrity for both pending and already processed events. A processed event with a missing required consumer registration or a missing required delivery acknowledgement is reported as incomplete, even though its processing timestamp is set. Pending events may legitimately have partial delivery acknowledgements while waiting for the remaining required consumers; those are not classified as corruption. Unexpected consumer acknowledgements remain independently reported. The global cutover gate includes these integrity findings and fails closed.


The mapped parity API independently enforces the same full-coverage gate before comparing checksums. This protects direct/internal callers as well as the explicit startup operator mode: any unreviewed source table, missing target DDL, missing current-fingerprint migration run, or non-completed import blocks the comparison rather than allowing a partial mapping set to appear fully matched.


### Cross-system projection rebuild response semantics

The PostgreSQL projection rebuild endpoint now returns a conflict response when the rebuilt checkpoint is `incomplete` or `integrity_failed`, while preserving the complete verification report in the response body. HTTP success is reserved for a fully verified cross-system ledger and project-audit chain. The rebuild remains read-only with respect to both immutable ledgers; it updates only the derived projection checkpoint.


### Outbox consumer lease-loss handling

Knowledge, Agent, and Asset consumers now distinguish a confirmed lease loss from a transient heartbeat error. If PostgreSQL reports that the exact worker/generation lease is no longer current, the consumer does not attempt an ACK or NACK using the stale lease. It logs that the projection result may be replayed under a new lease and leaves recovery to the normal expiry/claim path. ACK and NACK remain fenced by event ID, worker identity, lease generation, and unexpired lease.

This does not make external projection side effects transactional with PostgreSQL. Projection handlers must remain idempotent because a worker can finish an external side effect immediately before losing its lease, then another worker can replay the event. This change prevents stale workers from treating a lost lease as a successful delivery; it does not claim exactly-once execution.


### Dedicated Outbox dead-letter recovery audit

Dead-letter event requeue operations now write to `runtime.domain_outbox_recovery_audit`, not `runtime.domain_cutover_audit`. Each record captures the event ID, domain, operator, mandatory reason, prior attempt count, and requeue timestamp. This keeps event-level recovery history separate from domain freeze/cutover/rollback history. The new PostgreSQL migration is `0075_domain_outbox_recovery_audit.sql`; startup foundation verification now requires migration version 75 and the audit table.


### Atomic reviewed cutover inventory refresh

Refreshing `runtime.domain_cutover_requirements` is now performed in one PostgreSQL transaction across all domains discovered from current-fingerprint reviewed mappings. Before writing any requirement row, the operation locks each existing `runtime.domain_migration_state` row with `FOR UPDATE` and refuses domains already frozen or cut over. This prevents a partial inventory refresh when a later domain is protected, and serializes the refresh against concurrent freeze transitions. A failed validation or write rolls back the entire refresh; it does not change write routing or approve cutover.


### Freeze and cutover approval parity gates

Domain checksum rows are now immutable per source revision: a checksum update must advance the revision, and checksum writes are fenced by a lock on the corresponding `runtime.domain_migration_state` row. Once a domain is frozen or cut over, checksum writes are rejected.

The freeze operation locks the domain state row and rechecks the exact configured table set, row counts, per-table digests, source/import revision, and aggregate source/target digest before changing the state to `frozen`. Missing, extra, stale, or mismatched checksum rows block the freeze.

Cutover approval repeats the frozen-state and exact table-set checks under the same domain-state lock. The requested rollback window must be at least the configured `minimum_rollback_seconds` and remain within the supported 1-hour to 30-day range. These checks do not automatically initiate a freeze or cutover; the existing explicit operator action is still required.


### Architecture correction: PostgreSQL owns durable domain data; Elasticsearch is execution-scoped

The durable Knowledge, Agent and Asset records are owned by PostgreSQL. The Knowledge source/version/artifact catalog, Agent lifecycle records and Asset lifecycle/artifact records must not be copied into long-lived Elasticsearch indexes as a second durable store.

The Knowledge, Agent and Asset outbox consumers have been changed accordingly:
- Knowledge events confirm that the referenced source version is durably present in the PostgreSQL Knowledge schema.
- Agent lifecycle events remain in the PostgreSQL domain/outbox records. The explicit project archive upsert/delete events continue to perform their PostgreSQL User-domain side effect.
- Asset lifecycle events remain in PostgreSQL and are no longer mirrored into a permanent Elasticsearch index.

Elasticsearch is reserved for retrieval context staged for a specific execution. Persistent Elasticsearch dense-vector retrieval is disabled; ANN retrieval uses immutable local HNSW artifacts, while lexical candidate lookup uses the PostgreSQL Navigation term index and bounded reads from the immutable Knowledge Generation files. The existing execution-scoped workspace lease, workspace filters, response-delivery cleanup and TTL orphan reclamation remain the Elasticsearch lifecycle boundary. Retrieval documents are removed when the execution is safely acknowledged and no active Agent task remains; TTL reclamation handles abandoned executions.

Legacy generation-scoped Elasticsearch vector indices created by older builds are not used by the current Retriever after this correction. They are intentionally not deleted by the legacy domain-projection cleanup because they use a separate index prefix and require their own inventory, alias/reference check, backup and explicit cleanup procedure.

Migration `0076_knowledge_outbox_postgres_confirmation.sql` rebinds pending outbox consumer contracts from the legacy Elasticsearch projection identities to PostgreSQL confirmation identities. Already processed events retain their historical consumer identity. The migration is required at startup (minimum migration version 76).

This correction stops new permanent domain copies from being written to Elasticsearch. It does not yet purge historical legacy documents from Elasticsearch; that requires a separately controlled, record-kind-scoped cleanup after checking existing index contents and active readers. Do not delete whole indexes.


### Operator-only cleanup of legacy Elasticsearch domain projections

After deploying the build containing migration 0076 and confirming that the new PostgreSQL confirmation consumers are active, legacy durable-domain copies can be inventoried and removed without deleting execution-scoped workspace records.

The cleanup targets only these exact `record_kind` values:
- `crai-workspace-v1-documents`: `knowledge_source_version`
- `crai-workspace-v1-agent-results`: `asset_job_lifecycle`, `agent_dispatch`, `agent_run`, `agent_round_plan`, `agent_action_checkpoint`, `agent_inter_message`

The configured `CRAI_ELASTICSEARCH_INDEX_PREFIX` is respected. No whole-index delete is issued. Records without one of the exact legacy `record_kind` values, including execution-scoped workspace records, are excluded.

Run the read-only inventory first by starting the backend with:
- `CRAI_ELASTICSEARCH_INSPECT_LEGACY_DOMAIN_PROJECTIONS=1`

The inventory mode exits without deleting anything. For the destructive pass, set:
- `CRAI_ELASTICSEARCH_PURGE_LEGACY_DOMAIN_PROJECTIONS=1`
- `CRAI_ELASTICSEARCH_PURGE_CONFIRM=PURGE_LEGACY_DOMAIN_PROJECTIONS`

This is a one-shot operator mode: it prints the scoped inventory, runs the exact `record_kind` delete-by-query operations with conflict-abort semantics, prints the deletion counts, and exits before starting background workers or HTTP listeners. It does not touch PostgreSQL or SQLite data. Preserve Elasticsearch snapshots/backups according to the deployment's recovery policy before running the destructive pass.
