# Universal Ephemeral Cognitive Workspace Architecture

## Decision

CRAI uses one execution-scoped Elasticsearch Workspace as the shared, disposable working surface for **all Agent and LLM reasoning**. This includes Planner/Architect, Developer, Researcher, Reviewer, Tester, tool-using agents, primary LLM reasoning, evidence gathering, verification, and intermediate orchestration.

The PostgreSQL database is the only durable domain store and the control plane for execution identity and recovery. It stores the minimum state needed to identify, authorize, schedule, resume, cancel, observe, and clean up an execution. It must not become a second home for temporary workspace content.

**Anything needed only to perform the current reasoning task belongs in Elasticsearch, is read and updated there by the participating agents, and is deleted when the task is terminal.**

This does not mean the LLM process itself reads Elasticsearch. CRAI retrieves bounded, relevant context from the workspace and sends it to the model. Prompt tokens and inference KV cache exist in process memory/VRAM only for inference.

## Ownership and lifetime

| Store | Owns | Lifetime |
|---|---|---|
| PostgreSQL | User/project/agent identity, execution and task IDs, parent-child links, status, lease, cancellation, permissions, durable result metadata, approved evidence/experience references, Outbox, recovery state, telemetry and Navigation authority | Persistent |
| Elasticsearch shared workspace indices | Materialized document/chunk context, retrieval candidates, temporary evidence, plans, reasoning notes, problems, relationships, tool outputs, agent results, handoffs, reviewer/tester feedback and other intermediate reasoning artifacts | One execution; TTL/orphan recovery is a safety net |
| Local Storage | Original and derived Knowledge artifacts, generation-managed files, immutable HNSW artifacts | Persistent / generation-managed |
| RAM | Bounded selected context, serialization buffers and request-local objects | Request/stage |
| GPU VRAM | Model weights and inference KV cache | Runtime/inference |

Do not persist workspace bodies in PostgreSQL task JSON, `details_json`, durable task payloads, Outbox payloads, or parallel SQLite records. Durable rows may contain workspace/execution IDs, status, timestamps, compact summaries required for user-visible final state, and stable references to approved durable artifacts.

## Universal workspace contract

1. Every top-level request, Agent run, sub-agent task, reviewer/tester pass and background reasoning execution has a server-generated durable `execution_id`. A logical collaboration has one root `workspace_id`; child executions retain parent identity and join the root workspace. Independent background reasoning executions receive independent workspace roots. PostgreSQL stores the trusted execution-to-workspace binding.
2. Every workspace record includes `workspace_id`, `execution_id`, `record_kind`, timestamp, owner/role/stage where relevant, and source provenance.
3. All agents participating in one execution use the same workspace identity. Role ownership and revision metadata distinguish their contributions without copying the full workspace into PostgreSQL.
4. All workspace queries must filter by the active `workspace_id`; cross-workspace reads and writes are prohibited.
5. Agents and LLMs retrieve only relevant records. Context construction applies token, byte, record-count and result-count budgets. Do not pass the entire workspace into every model call.
6. Original documents and chunks remain authoritative in their existing durable source. Workspace records carry source IDs, generation/version, location and checksum so temporary materializations can be traced.
7. Intermediate reasoning, plans, problems, evidence material, handoffs, tool outputs and agent/reviewer/tester results remain in Elasticsearch.
8. Only explicitly approved final results, durable metadata, or validated Persistent Experiences may be promoted to PostgreSQL or immutable local artifacts. Promotion is a separate validation step, not an automatic workspace dump.

## Shared index layout

One Elasticsearch cluster uses a small fixed set of shared indices. CRAI does not create a physical index per request.

- `crai-workspace-v1-documents`
- `crai-workspace-v1-evidence`
- `crai-workspace-v1-problems`
- `crai-workspace-v1-agent-results`
- `crai-workspace-v1-reasoning`
- `crai-workspace-v1-relationships`
- `crai-workspace-v1-metadata`

Every record must be partitioned by `workspace_id`. Execution identity and role/stage fields provide traceability. Search APIs must enforce the active workspace filter in the backend, not trust a client-supplied workspace ID.

## Execution lifecycle

1. Create durable execution/task identity and initial control state in PostgreSQL.
2. Create an isolated workspace in Elasticsearch and establish its lease/metadata.
3. Resolve the required Knowledge and Navigation sources from their authoritative stores.
4. Materialize only task-relevant documents, chunks, evidence candidates and context into the execution workspace.
5. Planner, Agent roles, tools, primary LLM and independent reviewer/tester stages read and write the same workspace as they collaborate. They retrieve bounded slices rather than accumulating an unbounded prompt.
6. Keep durable execution state in PostgreSQL: status, lease, cancellation, parent-child identity, checkpoints needed for control/recovery, and compact final metadata. Do not store intermediate workspace bodies there.
7. On terminal completion, persist only approved final results and durable references, close workspace admission, wait for active users/leases to finish, and delete all records belonging to that workspace.
8. On cancellation/failure, run the same cleanup path. If the process crashes or cleanup fails, PostgreSQL recovery state and the Elasticsearch TTL/orphan sweep reclaim the workspace.
9. Never delete an entire shared index as part of per-execution cleanup. Delete only records scoped to the exact workspace identity.

## Failure and recovery rules

- Workspace cleanup is idempotent. Repeated cleanup attempts must be safe.
- A workspace cannot be deleted while an active admitted stage still uses it.
- Terminal execution state and cleanup state are tracked durably in PostgreSQL.
- TTL/orphan cleanup is a backstop for crash and disconnect cases, not the normal completion path.
- Recovery must verify workspace ownership and execution identity before deleting records.
- If Elasticsearch is unavailable, a required-workspace execution fails explicitly or enters a defined retry/recovery state. It must not silently persist the missing workspace body in PostgreSQL or SQLite.
- Workspace records are disposable. If a crashed execution must be resumed, recreate the workspace from durable source artifacts and the minimum PostgreSQL control state; do not assume transient intermediate records survived.

## Retrieval and artifact boundaries

- ANN retrieval uses immutable local HNSW artifacts, validated against generation/model fingerprints.
- BM25 and Navigation use PostgreSQL-owned durable search paths.
- Retrieval candidates and selected source material are staged into Elasticsearch only for the active execution.
- Elasticsearch is not a permanent Knowledge catalog, vector store, Navigation database, or domain system of record.
- Artifact generation and replacement must be atomic. Do not remove an artifact still referenced by an active execution.

## Configuration

- `CRAI_ELASTICSEARCH_URL`: local Elasticsearch endpoint, for example `http://127.0.0.1:9200`.
- `CRAI_ELASTICSEARCH_API_KEY`: optional API key.
- `CRAI_ELASTICSEARCH_USERNAME` / `CRAI_ELASTICSEARCH_PASSWORD`: optional Basic authentication pair.
- `CRAI_ELASTICSEARCH_INDEX_PREFIX`: shared index prefix, default `crai-workspace-v1`.
- `CRAI_ELASTICSEARCH_TIMEOUT_SECS`: HTTP timeout, default 5 seconds.
- `CRAI_ELASTICSEARCH_REQUIRED`: production must set this to true. A false value is transitional/degraded mode only and must not admit universal Agent/LLM reasoning executions without a verified Elasticsearch workspace.
- `CRAI_COGNITIVE_WORKSPACE_TTL_SECS`: orphan cleanup age, default 21600 seconds.

## Implementation status

This document is the target contract, not a claim of full implementation. The existing `cognitive_workspace` module provides shared indices, workspace-scoped records, leases, search, deletion and TTL reclamation for supported execution paths. Project QueryExecution roots and their child Agent Runs now receive durable PostgreSQL bindings before Agent role output persistence. The legacy task-details workspace projection has been disabled, and delivery cleanup writes lifecycle state to the PostgreSQL binding ledger. However, independent Agent roots, live crash/restart validation of the recovery worker, all legacy SQLite Agent callers, domain-specific external Outbox side effects and universal reasoning-path coverage remain outstanding. Generic PostgreSQL confirmation consumers now service Agent, Knowledge, Asset, and Evidence event receipts. Agent role output now fails closed when no active durable workspace binding exists. These paths must be completed before universal compliance can be declared.

## Verification gates

- Every Agent/LLM/tool/reviewer/tester reasoning path uses an execution-scoped workspace.
- No transient workspace body is written to PostgreSQL task details, Outbox payloads or SQLite.
- Workspace isolation and parent/child execution identity are enforced server-side.
- Context budgets are enforced for model calls and workspace search.
- Success, failure, cancellation, disconnect and crash paths clean up only the matching workspace.
- Orphan recovery is idempotent and does not delete active workspaces.
- Durable final-result promotion is explicit and provenance-preserving.
- Build, unit/integration tests and CI pass. Any check not run is reported as unverified.

## Architecture review

The design has been formally reviewed and approved with implementation conditions. See [Universal Ephemeral Cognitive Workspace Architecture Review](architecture/universal-ephemeral-workspace-design-review.md) for the identity model, PostgreSQL/Elasticsearch saga boundary, isolation, concurrency, failure handling, data promotion, and verification gates. Approval of the design is not a claim that implementation or cutover is complete.
