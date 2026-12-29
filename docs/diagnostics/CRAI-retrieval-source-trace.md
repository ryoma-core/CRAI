# CRAI Retrieval Path Source Trace

## Scope
This report traces the current `master` implementation for the 2026-12-29 runtime diagnostics. It separates source-code behavior from observations that require rebuilding/restarting the user's Windows services.

## Confirmed call graph

1. `backend/src/main.rs::main`
   - Reads `CRAI_CHAT_HYBRID_RETRIEVAL_ENABLED`, falling back to legacy `CRAI_HYBRID_RETRIEVAL_ENABLED`.
   - If neither is set, chat hybrid retrieval defaults to **enabled**.
   - `CRAI_KNOWLEDGE_ANN_ENABLED` is opt-in and defaults to **disabled**.
   - Logs the effective hybrid/ANN flags at Backend startup.
   - Creates and initializes `WorkspaceManager`; this is not merely a health-check-only object.

2. Chat query execution in `backend/src/main.rs`
   - Calls `GenerationRetrieverRegistry::get_or_load` for the active Generation.
   - When hybrid retrieval is enabled, calls `Retriever::search_hybrid_chunk_refs_with_trace`.
   - If the hybrid result is empty or unavailable, falls back to `navigation::search_knowledge_chunk_refs`.
   - SQLite Navigation selects Item metadata; selected Item artifacts are read from immutable Generation document JSONL on demand.
   - The selected references are then staged into the execution-scoped Elasticsearch Cognitive Workspace.

3. `backend/src/retriever_registry.rs`
   - Serializes cache misses to avoid duplicate index builds.
   - Reuses the immutable Retriever for an unchanged Generation/configuration key.
   - On a miss, loads BM25 and validates optional ANN artifacts in a blocking task.

4. `backend/src/retriever.rs`
   - Runs Disk BM25 queries in `spawn_blocking`.
   - ANN is used only when the explicit ANN flag is enabled, a compatible embedding provider is configured, and a matching validated HNSW artifact exists.
   - Captures channel-local hit counts, unique IDs, MRR, and fallback reasons.
   - RRF fuses BM25 and available ANN channels, then validates IDs against the BM25-backed Chunk map.

5. `backend/src/navigation.rs`
   - SQLite stores metadata-only `knowledge_item` navigation rows.
   - Chunk bodies and chunk numbers are resolved from `Generation/documents/{document_id}.jsonl`.
   - It is a distinct fallback/navigation path, not the same thing as the Disk BM25 SQLite artifact.

6. `backend/src/cognitive_workspace.rs`
   - Elasticsearch stores execution-scoped Documents, Evidence, Problems, Agent Results, Reasoning, Relationships, and Metadata.
   - Chat stages bounded retrieved records into this workspace and performs follow-up searches after a visibility barrier.
   - SQLite remains durable state; Elasticsearch is the ephemeral per-execution retrieval/reasoning workspace.

## Findings

### F1. ANN is intentionally opt-in
The observed `ann.enabled=false` is consistent with source code when `CRAI_KNOWLEDGE_ANN_ENABLED` is unset. This is not, by itself, a defect. BM25 should still operate as the lexical channel when chat hybrid retrieval is enabled.

### F2. Hybrid chat retrieval defaults to enabled in current source
The current source does not default chat hybrid retrieval to disabled. It checks the chat-specific variable first, then the legacy variable, and defaults to true. Therefore the historical metadata value `hybrid_chat_retrieval_disabled_or_unavailable` cannot be attributed to the current default without matching it to the exact Backend binary, startup log, and retrieval execution. A stale binary or an explicit false override remains possible.

### F3. Navigation and BM25 use separate SQLite-backed structures
The BM25 artifact is `Generation/bm25-v4.sqlite`, loaded by `DiskBm25Index`. Navigation catalog metadata is in the Agent DB table `navigation_source_catalog`. The latter does not contain every Chunk body; Chunk bodies are read from per-document JSONL artifacts. Treating their metrics as one SQLite channel is incorrect.

### F4. Elasticsearch is integrated after initial candidate retrieval
The chat path first obtains ranked Chunk references from BM25/ANN or Navigation fallback. It then stages bounded Documents into Elasticsearch and searches the execution-scoped workspace. Thus Elasticsearch health/green status alone does not prove the initial BM25/ANN candidate path is healthy. Conversely, a Workspace initialization success does not prove a given execution successfully staged and searched Evidence.

### F5. Empty channel metrics need explicit diagnosis
A RetrievalRun with 40 candidates but no channel hits is not enough to establish that BM25 returned zero. It may reflect a different fallback path, a trace not being attached, a stale Backend binary, or a later metadata projection. The newly added retriever trace logs actual per-channel counts and fallback reasons at the execution point.

### F6. Expensive BM25 build and query work need timing separation
Index construction happens on a Retriever cache miss; query-time BM25 runs on Tokio's blocking pool. These must be measured separately. A large build-progress count is not evidence that every chat request rebuilds the index. Registry cache-hit/miss and load-duration diagnostics have been added to make this distinction observable.

## Instrumentation added on master

- `backend/src/retriever_registry.rs`
  - Logs cache hit/miss, Generation, source-file presence, ANN policy, embedding model identities, load duration, vector-index state, and document count.
- `backend/src/retriever.rs`
  - Logs BM25/ANN/secondary-ANN channel hits, unique counts, MRR, ANN candidate validation counts, fused result count, and fallback reasons for traced hybrid searches.

These logs do not print query text, credentials, document contents, or user data.

## Remaining implementation work

1. Use the new logs after rebuilding/restarting Backend to determine whether BM25 itself returns hits, whether ANN is absent only by policy, and whether Navigation fallback is being selected.
2. Add request-level timing and outcome logs around the main chat fallback and Elasticsearch stage/search/visibility barrier. The large `main.rs` chat handler is intentionally not rewritten blindly; the next patch should be made against narrow, exact blocks after validating the current source.
3. Investigate the observed SQLite query max latency separately from BM25 query time. User/Agent DB telemetry and Disk BM25 query timings are different measurements.
4. Only after the new evidence identifies the failing stage, change defaults or retrieval behavior. Do not enable ANN blindly: ANN requires matching HNSW artifacts and the configured embedding provider.

## Verification boundary
The commits change GitHub `master` source only. No CI was run and no local Windows build, service restart, Elasticsearch query, or runtime behavior was verified in this work session.


## Follow-up instrumentation committed

The next implementation pass added request-stage and dependency timing:

- Chat retrieval logs now distinguish hybrid candidate count, Navigation fallback usage, Navigation fallback duration, total initial retrieval duration, Generation, ANN policy, planned query count, and top-K.
- Hybrid retrieval logs now include BM25 blocking-task duration and primary/secondary embedding duration. BM25 blocking-task join failures are no longer silently converted to an empty result; they are recorded as fallback reasons and emitted to the Backend log.
- Elasticsearch logs now include Bulk item counts and elapsed time, refresh duration, and Workspace search result count and duration. Query text and document contents are not logged.
- Chat Workspace summary logs report enablement/required state, lease availability, staging success, Evidence readiness, candidate counts, and total Workspace stage duration.
- SQLite Writer logs slow durable-admission waits (50 ms threshold) with requester label, statement count, elapsed time, and whether a deadline was applied. It does not log SQL bind values or statement contents.

## Measurement limitations

- The SQLite Writer admission metric measures queue capacity plus durable journal-admission acknowledgement; it is not the SQL execution duration.
- Existing SQLite pool telemetry reports active/idle/size snapshots every 30 seconds. It is not a per-query latency profiler.
- Elasticsearch Bulk retry logging currently reports the configured retry budget, not the exact number of retries actually consumed. Individual failures still propagate to the caller and the Chat stage summary marks staging failure.
- BM25 timing includes the blocking-task scheduling and join interval, not just SQLite's internal query execution.
- Local service behavior is unverified until the updated Backend is built and restarted. No CI was run.
