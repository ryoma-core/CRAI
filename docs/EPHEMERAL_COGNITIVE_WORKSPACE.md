# Ephemeral Cognitive Workspace Architecture

## Decision

CRAI keeps durable application state in PostgreSQL and immutable Knowledge / local artifact files. Elasticsearch is introduced as a **temporary, execution-scoped retrieval workspace**, not as a replacement database for User, Agent, LLM, Navigation, or Knowledge data.

A user request creates one workspace. Retrieval and reasoning components can write intermediate documents, evidence, problems, agent results, reasoning notes, and relationships into shared Elasticsearch indices. All records carry a mandatory `workspace_id` and `execution_id`. The workspace is reclaimed after execution completion, cancellation, or failure. A startup TTL sweep recovers data left behind by a process crash.

## Storage boundaries

| Store | Responsibility | Lifetime |
|---|---|---|
| PostgreSQL | Durable user, agent, execution, navigation, task identity, lifecycle and application state | Persistent |
| Knowledge source/catalog/chunk artifacts | Authoritative Knowledge Items and Chunks | Persistent / generation-managed |
| Elasticsearch shared indices | Temporary per-execution search and relationship workspace | Execution-scoped, TTL fallback |
| RAM | Bounded active working set and request-local objects | Request / task |
| GPU VRAM | Model weights and inference KV cache | Runtime / inference |

Knowledge Items and Chunks are not a separate database. Their authoritative source remains the existing Knowledge pipeline artifacts. Navigation remains the cross-source catalog and resolver; Elasticsearch does not replace Navigation.

## Shared index layout

One Elasticsearch cluster is used. CRAI does not create a physical index for each request. It creates a small fixed set of shared indices with workspace isolation:

- `crai-workspace-v1-documents`
- `crai-workspace-v1-evidence`
- `crai-workspace-v1-problems`
- `crai-workspace-v1-agent-results`
- `crai-workspace-v1-reasoning`
- `crai-workspace-v1-relationships`
- `crai-workspace-v1-metadata`

Each document includes `workspace_id`, `execution_id`, `record_kind`, `created_at_unix`, and source-specific metadata. Queries must filter by `workspace_id`; cross-workspace reads are prohibited.

## Execution lifecycle

1. Persist QueryExecution and its durable identity in PostgreSQL.
2. Create a random workspace ID and a metadata record.
3. Retrieve from Knowledge and Navigation, then stage only task-relevant results in the workspace.
4. Let reasoning/agent stages retrieve and relate records by workspace ID instead of accumulating every intermediate result in the model prompt.
5. Build a bounded context from selected evidence and send it to the LLM. The model still uses context and KV cache; this design reduces and controls their size rather than eliminating them.
6. Delete all workspace records on terminal execution. If the process crashes or deletion fails, a startup TTL sweep reclaims expired records.

## Safety and correctness

- PostgreSQL and Knowledge artifacts remain authoritative; Elasticsearch is disposable and rebuildable.
- No workspace record is promoted to Persistent Experience automatically. A separate validation/promotion policy must approve durable experience.
- Workspace IDs are generated server-side and never accepted from an untrusted client.
- All search operations are filtered by the active workspace ID.
- Index creation uses one shard and zero replicas for a single-node local Windows deployment. This is a resource-conscious default, not a high-availability configuration.
- Elasticsearch is optional during migration. If `CRAI_ELASTICSEARCH_REQUIRED=1`, startup must fail when the endpoint is missing or unhealthy. Otherwise CRAI logs degraded mode and retains the existing retrieval path.
- Bulk writes are bounded; search result sizes are capped.
- TTL cleanup is a crash-recovery backstop, not the primary cleanup path.

## Windows configuration

- `CRAI_ELASTICSEARCH_URL`: local endpoint, for example `http://127.0.0.1:9200`.
- `CRAI_ELASTICSEARCH_API_KEY`: optional API key.
- `CRAI_ELASTICSEARCH_USERNAME` / `CRAI_ELASTICSEARCH_PASSWORD`: optional Basic authentication pair.
- `CRAI_ELASTICSEARCH_INDEX_PREFIX`: shared index prefix, default `crai-workspace-v1`.
- `CRAI_ELASTICSEARCH_TIMEOUT_SECS`: HTTP timeout, default 5 seconds.
- `CRAI_ELASTICSEARCH_REQUIRED`: require a healthy Elasticsearch service at startup, default false.
- `CRAI_COGNITIVE_WORKSPACE_TTL_SECS`: orphan cleanup age, default 21600 seconds.

The initial implementation uses the existing `reqwest` dependency and Elasticsearch REST APIs. It does not add a JVM or Elasticsearch SDK dependency to the Rust backend.

## Rollout stages

1. Workspace lifecycle and shared index management.
2. Stage retrieval candidates and evidence in the active workspace.
3. Route iterative agent/reasoning retrieval through workspace-scoped search.
4. Add bounded memory/IO telemetry and backpressure.
5. Benchmark Windows HDD/SSD, RAM/VRAM, Recall@K, answer evidence quality, and end-to-end latency.
6. Enable required mode only after the local Elasticsearch service and Windows recovery tests pass.
