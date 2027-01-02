# Universal Ephemeral Cognitive Workspace: Architecture Review

> Decision: **APPROVED WITH IMPLEMENTATION CONDITIONS**  
> Scope: CRAI PostgreSQL / Elasticsearch / Local Storage / RAM-VRAM boundaries.  
> This review validates the target architecture; it does not claim migration or runtime verification is complete.

## 1. Executive decision

The proposed architecture is sound for CRAI and should remain the governing design:

- PostgreSQL is the sole durable domain store and execution control plane.
- Elasticsearch is the shared, temporary cognitive workspace for every Agent and LLM reasoning participant.
- Local Storage owns source Knowledge artifacts and immutable, generation-managed HNSW artifacts.
- RAM/VRAM owns request-local context, model runtime state, and inference KV cache.
- A workspace is deleted after its logical execution reaches a terminal state and all admitted users have left.

**If data exists only to help the current Agent/LLM execution reason, it belongs in that execution's Elasticsearch workspace and must not be copied into durable PostgreSQL task payloads or SQLite.**

No fundamental redesign is required. The conditions below are implementation requirements, not reasons to return to a mixed SQLite/PG/ES design.

## 2. Store responsibility and authority

| Component | Authoritative responsibility | Must not become |
|---|---|---|
| PostgreSQL | User/project/agent identity, task and execution identity, parent-child mapping, status, leases, cancellation, permissions, durable final metadata, approved durable references, Outbox, recovery, telemetry, Navigation metadata | A second store for transient prompts, intermediate reasoning, retrieved document bodies, tool output, handoff content |
| Elasticsearch | Execution-scoped documents/chunks, retrieval candidates, evidence working sets, plans, reasoning, problems, relationships, tool outputs, Agent results, handoffs, review/test feedback | Permanent Knowledge catalog, Navigation authority, permanent vector DB, durable domain authority |
| Local Storage | Original/derived Knowledge artifacts and immutable HNSW generation artifacts | Mutable per-request reasoning store |
| RAM/VRAM | Bounded prompt context, serialization buffers, model weights and inference KV cache | Durable recovery store |

PostgreSQL may retain compact, user-visible final summaries where the product requires them. These are promoted final results, not a shadow copy of the workspace. Stable source IDs, artifact generation IDs, checksums, and approved evidence references may be durable.

## 3. Workspace identity model

A logical collaboration has one workspace root and one workspace identity. Every participating process and child role resolves to that same workspace.

- PostgreSQL assigns durable IDs to the top-level execution, Agent Run, tasks, and child executions.
- A durable mapping associates each execution/task identity with the root workspace identity and owning root execution.
- Child role invocations may have distinct execution IDs for fencing, cancellation, telemetry, and lineage, but join the parent's workspace when part of the same collaboration.
- Independent background reasoning jobs receive independent workspace roots.
- Elasticsearch records carry workspace_id, execution_id, parent_execution_id when applicable, record_kind, role/stage, revision, timestamps, and provenance.
- The backend resolves workspace identity from trusted PostgreSQL execution state. A client or model cannot choose an arbitrary workspace ID.
- Every Elasticsearch search, update, and delete is constrained by the resolved workspace ID and, where appropriate, execution ID.

This avoids splitting one collaboration into isolated per-role workspaces or sharing data between unrelated executions.

## 4. Lifecycle and state transitions

1. In one PostgreSQL transaction, create durable execution/task identity, parent-child links, initial status, and a compact lifecycle/outbox event.
2. Create the Elasticsearch workspace and establish its metadata/lease. Persist the workspace binding and lifecycle checkpoint in PostgreSQL. PostgreSQL and Elasticsearch do not share a transaction, so this is a recoverable saga, not a distributed atomic commit.
3. Admit Agent/LLM/tool/reviewer/tester stages only after the workspace is active and its identity binding is verified.
4. Materialize only bounded, relevant source content from authoritative Knowledge/Local Storage into Elasticsearch.
5. All collaborating stages read/write the same workspace. Each record has ownership and revision metadata; concurrent updates use deterministic IDs or optimistic concurrency.
6. Persist only control-plane changes and compact durable outcomes to PostgreSQL. Intermediate outputs remain in Elasticsearch.
7. On terminal execution, stop new admissions, close the workspace fence, wait for active leases/admissions to drain, promote approved final results, then delete all records scoped to the exact workspace.
8. If cleanup fails, record cleanup-pending/recovery state in PostgreSQL and retry idempotently. TTL/orphan sweep is a backstop, not the normal completion mechanism.
9. On crash, do not assume transient workspace data is recoverable. Recreate the workspace from durable source artifacts and minimum control state, or mark the execution failed/recoverable according to checkpoint policy.

A workspace must never be deleted merely because one child role completed while sibling roles remain active.

## 5. PostgreSQL and Elasticsearch consistency

There is no cross-store ACID transaction. Treat workspace creation, binding, close, and deletion as a saga:

- PostgreSQL owns durable intent and recovery state.
- Elasticsearch operations are idempotent and scoped by stable workspace identity.
- Outbox events carry IDs, revisions, and compact metadata only, never workspace bodies.
- Consumers are at-least-once and idempotent.
- A workspace is usable only after ES creation and PG binding are both confirmed.
- A PG execution with a missing ES workspace must fail closed or enter explicit recovery. It must not silently continue with empty context or fall back to SQLite.
- Cleanup completion is recorded only after ES confirms deletion, including a verified zero-record result for an already-deleted workspace.

## 6. Isolation, security, and provenance

- Workspace identity is resolved server-side from durable execution/task ownership.
- Every ES query applies a mandatory workspace filter. Query text alone is never an isolation boundary.
- Use least-privilege Elasticsearch credentials and restrict network access to CRAI services.
- Model-generated tool arguments cannot supply raw index names, workspace IDs, or unrestricted ES queries.
- Validate record kind, size, provenance, source generation, and ownership before indexing.
- Original document/chunk authority remains outside ES. Materializations reference source IDs, immutable generation/version, checksum, and locator.
- Do not put secrets, credentials, or unrelated user data into a workspace unless required and authorized.

## 7. Concurrency and performance

- Use fixed shared indices, not one physical index per execution.
- Use deterministic record IDs for replaceable logical sections and append-only IDs for immutable events.
- Use optimistic concurrency or revision checks where multiple agents may update one logical record.
- Bound bulk batch size, record size, search size, context bytes, token budget, and concurrent ES requests.
- Never load the full workspace into each prompt. Retrieve by role, stage, record kind, provenance, relevance, and recency.
- Keep HNSW generation publication atomic. An active execution pins its generation; old generations are reclaimed only after no active execution references them.
- Do not make PostgreSQL perform large body reads/writes to compensate for ES latency.

## 8. Failure handling

| Failure | Required behavior |
|---|---|
| PostgreSQL unavailable | Do not create an untracked execution; reject or retry before admission |
| Elasticsearch unavailable at creation | Keep durable recovery intent, retry within policy, or fail execution; never use SQLite fallback |
| ES workspace missing during reasoning | Hard error and recovery/failure transition, not an empty result |
| Worker crash | PG lease expiry/recovery identifies stale execution; recreate or fail workspace explicitly |
| Child role fails | Record durable control outcome; keep shared workspace while parent/siblings remain active |
| Parent cancellation | Stop admissions, cancel/drain children, then cleanup |
| ES cleanup timeout | Mark cleanup pending; retry idempotently; TTL/orphan sweeper handles abandoned records |
| Duplicate Outbox delivery | Idempotency key and consumer checkpoint prevent duplicate transitions |
| Stale worker writes | Fencing token/lease epoch rejects writes after ownership changes |

## 9. Data promotion and retention

Promotion is explicit and allow-listed: final result metadata needed after execution; approved evidence references and durable source locators; validated persistent experience or Knowledge artifacts; and audit/telemetry facts required for operations. Do not serialize the entire workspace into a PostgreSQL JSON column. Do not retain raw intermediate reasoning, tool output, retrieved document bodies, or role handoff payloads in task details, Outbox payloads, or parallel SQLite tables.

Workspace deletion removes all temporary records for that workspace from every shared workspace index. Deletion is bounded, retryable, and verified. TTL is a safety net for abandoned records.

## 10. Retrieval boundary

- PostgreSQL Navigation/catalog metadata resolves durable source identity and locators.
- Local immutable HNSW artifacts provide ANN retrieval.
- PostgreSQL-owned BM25/navigation metadata provides durable lexical/navigation search where applicable.
- Selected source material and retrieval candidates are materialized into the active ES workspace.
- ES stores the temporary working set and supports cross-role reasoning over it.
- CRAI backend services assemble bounded context for the model; the model does not need direct ES credentials or unrestricted ES access.

## 11. Required implementation sequence

1. Introduce and verify PostgreSQL execution-to-workspace binding, including root/child identity and fencing.
2. Ensure every top-level Agent Run and independent background reasoning job creates a workspace before the first reasoning stage; child roles join the root workspace.
3. Replace SQLite persist_shared_agent_workspace and all _agent_workspace task-details reads with typed ES records and bounded retrieval.
4. Move Agent handoff, role output, reviewer/tester feedback, tool output, and intermediate evidence to ES.
5. Make required workspace APIs fail closed for missing workspace, disabled ES, indexing failure, and retrieval failure.
6. Wire terminal, cancellation, timeout, disconnect, and crash paths to the same close/drain/delete lifecycle.
7. Remove transient payload copies from PostgreSQL JSON, durable task payloads, Outbox, and SQLite.
8. Migrate remaining SQLite production repositories/workers and make PostgreSQL mandatory for production domain persistence.
9. Complete HNSW generation pinning/atomic publication and Outbox/recovery integration.
10. Run compile, unit, integration, failure-injection, data-parity, and CI checks. Only then consider user-run write freeze/cutover/rollback.

## 12. Verification gates

Architecture compliance is not declared until every reasoning path has a durable execution identity and active workspace binding; collaborating roles resolve to the intended shared workspace; no transient workspace body is stored in PG task details, Outbox payloads, or SQLite; missing ES workspace cannot silently become empty context; context and ES budgets are enforced; close fences reject new admissions and cleanup waits for active users; success/failure/cancellation/timeout/disconnect/crash paths are tested; cleanup is idempotent across fixed indices; HNSW generations remain pinned while active executions use them; PostgreSQL is the only production durable domain authority; and Build, tests, and CI pass.

## 13. Final assessment

**Approved.** The design is coherent and appropriate for CRAI. Its principal engineering risk is incomplete lifecycle and identity integration across legacy Agent/SQLite paths and the non-atomic PostgreSQL/Elasticsearch boundary. Implement binding, fencing, recovery, and cleanup without weakening the single-authority rule.
