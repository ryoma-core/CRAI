# PostgreSQL Bounded-Context Table Ownership Map

## Scope

This map is derived from the current `backend/src/database.rs` schema
initializers on the audited master revision. It identifies 84 distinct
`CREATE TABLE` names: 8 created by `initialize_user_schema` and 76 created
by `initialize_agent_schema`.

This is a **proposed PostgreSQL ownership mapping**, not a claim that the
tables have already been migrated or that all runtime SQL call sites have
been proven to belong to one owner. Several modules add tables through their
own initializers; those module-owned schemas still require a separate pass.

## Ownership rules

- One logical owner per table. Cross-context access should use a repository
  interface or an explicit projection, not direct writes into another schema.
- PostgreSQL schema names are the six bounded contexts already introduced:
  `user_domain`, `agent`, `runtime`, `evidence`, `knowledge`, and
  `telemetry`.
- Keep existing IDs and relationship semantics during import.
- Foreign-key references crossing schemas must be reviewed explicitly.
  PostgreSQL supports cross-schema foreign keys, but ownership and migration
  ordering still need to be designed.
- The SQLite source remains authoritative until migration validation and
  rollback criteria are met.

## Proposed table map

### user_domain (8 tables)

User conversations, messages, attachments, and retrieval/query history:

- `conversations`
- `messages`
- `attachments`
- `schema_migrations`
- `query_executions`
- `retrieval_runs`
- `retrieval_channel_hits`
- `retrieval_fallbacks`

Note: `schema_migrations` is SQLite-local migration bookkeeping. Do not
blindly import it as application data; PostgreSQL uses SQLx's
`_sqlx_migrations` for its own migration history. Preserve it only as source
provenance if required.

### agent (37 tables)

Agent runs, task coordination, experience, asset orchestration, and project
execution state:

- `asset_projects`
- `asset_pairing_codes`
- `asset_agents`
- `asset_directories`
- `asset_agent_commands`
- `asset_game_project_directories`
- `asset_jobs`
- `asset_conversation_messages`
- `asset_artifacts`
- `asset_promotions`
- `projects`
- `agent_runs`
- `agent_run_role_states`
- `agent_arbitration_labels`
- `agent_task_dispatches`
- `agent_project_dag_schedulers`
- `agent_task_role_states`
- `agent_inter_messages`
- `agent_inter_message_cursors`
- `agent_inter_message_deliveries`
- `agent_run_toolchain_jobs`
- `agent_run_asset_jobs`
- `agent_run_repair_attempts`
- `agent_repair_runs`
- `agent_repair_strategy_attempts`
- `agent_repair_strategy_memory`
- `agent_run_checkpoints`
- `agent_run_rounds`
- `agent_run_verification_checks`
- `agent_run_patch_batches`
- `agent_experiences`
- `agent_experience_consolidations`
- `agent_experience_embedding_consolidations`
- `project_patch_proposals`
- `project_patch_batches`
- `project_patch_batch_rollbacks`
- `project_patch_batch_items`

### runtime (15 tables)

Runtime execution state, permissions/audit, cross-system coordination, and
workspace/project mutation coordination:

- `agent_run_execution_state`
- `system_permission_grants`
- `system_permission_audit`
- `project_permission_grants`
- `project_execution_audit`
- `cross_system_events`
- `cross_system_projection_checkpoints`
- `semantic_repair_lineage_cursors`
- `semantic_repair_lineage`
- `project_patch_events`
- `project_patch_locks`
- `workspace_scan_runs`
- `project_tasks`
- `agent_project_plan_revisions`
- `project_file_changes`

### evidence (1 table)

- `agent_evidence_attestations`

### knowledge (11 tables)

- `knowledge_research_requests`
- `knowledge_research_candidates`
- `knowledge_sources`
- `knowledge_source_versions`
- `knowledge_artifacts`
- `knowledge_artifact_terms`
- `knowledge_claims`
- `knowledge_claim_reviews`
- `knowledge_acquisition_evaluation_datasets`
- `knowledge_acquisition_evaluation_cases`
- `knowledge_acquisition_evaluations`
- `knowledge_refresh_schedules`

### telemetry (1 table)

- `agent_runtime_probe_health`

### Needs ownership review (11 tables)

These tables are not assigned to a schema yet because their semantics span
multiple contexts or their ownership cannot safely be inferred from the table
name alone:

- `workspace_files`
- `workspace_semantic_files`
- `snapshot_blobs`
- `snapshots`
- `snapshot_files`
- `project_memory`
- `agent_runtime_pool_leases`
- `cognitive_profiles`
- `cognitive_experiences`
- `cognitive_experience_deletion_audit`
- `agent_run_execution_state`

The table above intentionally separates ambiguous ownership from an assumed
mapping. `agent_run_execution_state` is currently listed under runtime as a
candidate and also appears here for explicit review: decide whether the agent
owns its lifecycle or runtime owns admission/execution state before creating
the final DDL. Remove the duplicate after that decision.

## Critical relationship and migration-order checks

1. `messages` references `conversations`; `attachments` references
   `messages`. Preserve cascade behavior or replace it with explicit
   transactional deletion.
2. `query_executions` may reference `messages` and self-reference parent
   executions. Preserve nullable relationship semantics and deletion behavior.
3. `projects` is referenced by many agent/workspace records. Decide whether
   it is an agent-owned aggregate or a shared project identity in
   `user_domain`; do not split its ownership based only on the current
   SQLite file placement.
4. `agent_evidence_attestations` is a candidate for `evidence`; validate
   all writers and readers before moving it.
5. `cross_system_events` and `cross_system_projection_checkpoints` are
   candidates for the runtime/outbox boundary. Confirm that the new
   `runtime.outbox_events` does not duplicate their semantics.
6. Workspace and snapshot tables may contain file-system provenance and
   content-addressed data. Validate retention, deletion, and blob ownership
   before mapping them.
7. Cognitive memory tables need a clear distinction between agent-owned
   experience lifecycle and knowledge-owned reusable evidence.

## Next implementation gate

Before writing the SQLite importer, produce a verified table contract for
each candidate table:

- Primary key and generated-key behavior
- All columns, SQLite affinity, nullability, defaults, and generated columns
- Unique and partial indexes
- Foreign keys, delete/update actions, and cycles
- All readers and writers (module/function)
- Transaction boundaries and idempotency behavior
- Timestamp encoding and JSON serialization conventions
- Whether the table is operational state, derived cache, or rebuildable data

Only after this contract is complete should PostgreSQL DDL and importer code
be generated. The current inventory is a routing proposal, not permission to
move data or change runtime storage.
