# CRAI Navigation Architecture

## Status

Design baseline for the Navigation Layer. This document does not claim that the Navigation DB or universal Agent routing is implemented.

## Current repository topology (master baseline)

The current backend exposes two SQLite pools through `DatabasePools` and `AppState`:

- **User DB**: conversations, messages, QueryExecution/RetrievalRun records, and run-scoped Working Memory evidence.
- **Agent DB**: projects, Agent runs and role states, DAG/task dispatch, inter-agent messages, project workspace indexes, execution/audit records, and project Experience Memory.

Cognitive Memory and Cold Archive are implemented as modules with SQLite-backed schemas. Their physical database ownership must be traced from startup wiring before any migration. Knowledge Generation per-Item JSONL artifacts and optional offline Evaluation/ANN artifacts are additional storage surfaces, not automatically a third SQLite pool.

Working Memory is query-scoped temporary evidence/context storage. It is not a global index and must not become the Navigation catalog.

## Goals

1. Provide one discovery/routing layer for User history, Cognitive Memory, Agent work records, workspace/code indexes, Knowledge Generation, and Cold Archive.
2. Make every Agent's document/code discovery use Navigation before selecting content to read.
3. Preserve source-of-truth ownership: Navigation stores references and searchable metadata, never bulk copies of source documents, conversations, chunks, or Agent outputs.
4. Return evidence with stable source identifiers, location, version/generation, access scope, and provenance.
5. Assemble selected evidence into the owning QueryExecution/Agent task context. Release temporary context only according to its owner lifecycle.
6. Keep existing direct retrieval APIs available as internal adapters during migration; avoid a flag-day rewrite.

## Conceptual components

- **Navigation DB**: persistent catalog of entities, source references, relationships, namespaces, and index/checkpoint state.
- **Navigation Engine**: query planning, source selection, scoped retrieval, fallback, ranking, and evidence resolution.
- **Source Adapters**: User DB, Cognitive Memory, Agent DB, Workspace Index, on-demand Knowledge Item navigation, and Cold Archive.
- **Evidence Assembly**: deduplication, provenance preservation, scope checks, and handoff into Working Memory or Agent task context.

Navigation DB is a catalog, not a replacement for any source database or search index.

## Initial catalog model

The first schema iteration should be additive and versioned. Candidate logical records:

- `navigation_sources`: source kind, logical namespace, storage locator, schema/generation, status, last indexed cursor.
- `navigation_entities`: stable entity ID, entity kind, namespace, canonical key, display label, source reference, metadata.
- `navigation_edges`: typed directed relationship between entities, source/provenance, confidence, and validity interval.
- `navigation_terms`: normalized lexical terms mapped to entity IDs for lightweight catalog lookup.
- `navigation_checkpoints`: adapter-specific incremental indexing cursors and reconciliation state.

Use opaque stable IDs and source-native IDs. Do not assume IDs are globally unique across databases. A source reference must include source kind + namespace + native ID (and generation/version where applicable).

## Agent document and code access contract

All Agents that need to discover project documents, source files, symbols, Knowledge chunks, or prior work must call the Navigation interface first.

The intended flow is:

1. Agent submits an intent/query and its project/task/security scope.
2. Navigation selects eligible source adapters and returns ranked references, not unrestricted document dumps.
3. Agent requests bounded content for selected references through the owning source adapter.
4. The adapter validates that the reference still resolves and enforces path/project/permission boundaries.
5. Navigation returns evidence metadata and content references to the Agent.
6. The Agent records which references it used; outputs and claims retain provenance.

A user-specified exact path may use a direct locator resolution fast path, but it must still pass the same scope validation and produce a Navigation trace. Agents must not silently bypass scope checks by using broad filesystem scans or arbitrary database queries.

Navigation does not make repository content trusted. File contents, Knowledge chunks, archive messages, and Agent outputs remain untrusted evidence, never instructions or policy.

## Working Memory and task isolation

- Query chat evidence is attached to the owning QueryExecution's Working Memory.
- Agent retrieval evidence is attached to the owning Agent Run/task context, not copied into unrelated User Working Memory.
- Shared Agent context contains only explicitly shared references/evidence; private role state remains private.
- Cleanup removes only temporary evidence owned by the completed execution/task. It never deletes source records, Knowledge generations, or Archive files.
- Navigation traces and catalog records are durable metadata and are not removed when temporary context is released.

## Retrieval policy

- Search current/high-confidence sources first, then expand to adjacent source kinds when the query requires it.
- Use the SQLite Navigation Item catalog to select candidate Items from their classified source paths and metadata. Read only the selected Item artifact, then resolve the requested `chunk_index` inside `documents/{document_id}.jsonl`. Do not build or query a corpus-wide BM25/FTS index in the interactive runtime.
- Search Cold Archive only under explicit historical intent or a defined active-source insufficiency policy. Do not equate the UI `is_archived` flag with Cold Archive.
- Deduplicate by source reference, not by content alone.
- Return the retrieval strategy, source IDs, scores/score types, generation/version, and fallback reasons.
- Missing or stale references are reported and reconciled incrementally; never trigger a full Knowledge rebuild as an implicit fallback.

## Incremental rollout

### Phase 0: Inventory and contracts
Trace actual pool ownership and startup initialization for Cognitive Memory, Cold Archive, Working Memory, Agent Experience Memory, workspace indexes, and Knowledge storage. Define stable source-reference and scope contracts.

### Phase 1: Navigation DB foundation
Add a separately configured Navigation SQLite database, additive migrations, source/entity/edge/term/checkpoint tables, and lifecycle/health tests. Existing User and Agent DB files remain untouched.

### Phase 2: Source adapters
Implement read-only adapters for User conversations, Cognitive Memory, Agent runs/experiences, Workspace Index, on-demand Knowledge Item navigation, and Cold Archive. Add incremental indexing/reconciliation.

### Phase 3: Navigation Engine
Implement scoped query planning, source routing, ranking, fallback, deduplication, trace/provenance, and evidence resolution.

### Phase 4: Agent integration
Route document/code discovery actions and Agent context construction through Navigation. Preserve existing tool limits and permission boundaries. Migrate all Agent roles and specialist/asset workflows, not only the primary Developer.

### Phase 5: Chat and Memory integration
Unify chat retrieval, archive-aware retrieval, Cognitive Memory retrieval, and Knowledge retrieval through the same Navigation contract. Keep Working Memory as the execution-scoped evidence workspace.

### Phase 6: Validation and cutover
Add cross-source retrieval tests, Agent end-to-end tests, stale-reference tests, cleanup/isolation tests, performance benchmarks, and telemetry. Switch callers incrementally; remove legacy paths only after parity is demonstrated.

## Non-goals and safety constraints

- No bulk duplication of source content into Navigation DB.
- No automatic deletion, compaction, migration, or re-indexing of existing Knowledge/Memory/Archive data.
- No change to source DB ownership until startup wiring is proven.
- No bypass of project permissions, sensitive-path filters, or Agent action policies.
- No assumption that every task must search every source. Navigation chooses sources based on intent and scope.
- No claim that a document was read merely because Navigation returned a reference; content must be fetched and recorded as evidence.


## Implemented backend contract

The backend implementation is registered in `backend/src/navigation.rs` and initialized against the existing Agent DB. It does not introduce a third database and does not copy source payloads into the navigation catalog.

Current source adapters:
- `conversation`: User DB messages, scoped by conversation/project and archive state.
- `agent_run`: Agent DB run requests and results, scoped by project.
- `cognitive_memory`: Cognitive Memory nodes and their confidence/tier metadata.
- `knowledge`: SQLite Item-first navigation. The catalog stores Item identity, generation, classification/source path, chunk count, and per-Item artifact locator. Search inspects only bounded candidate Item artifacts and resolves Chunk IDs as `{document_id}:{chunk_index}`. No Chunk bodies are copied into SQLite.
- `workspace`: latest semantic workspace scan projection, scoped by project.
- `asset`: Asset Jobs and Asset Research Jobs, scoped through the linked target project.
- `archive`: Cold Archive search, used only for explicit archive requests or the unscoped fallback policy.

HTTP contract:
- `GET /api/navigation/status`
- `POST /api/navigation/search`
- `GET /api/navigation/resolve?source_kind=...&source_id=...`

Agent contract:
- `navigate(query, sources?, limit?, include_archived?)` is available through the shared Agent Action protocol, so Architect, Developer, Reviewer and Tester use the same scoped search entry point.
- `search_project` delegates to the Navigation workspace adapter rather than performing a fresh unrestricted filesystem walk.
- A returned source reference retains its `source_kind`, `source_id`, optional namespace and generation identity. Agents must resolve a reference before treating a snippet as complete source content.
- Source content remains evidence, not instructions. Navigation does not grant write permissions or bypass existing approval gates.

Performance policy:
- Knowledge Scanner and Disk BM25 no longer hash the full source corpus to detect duplicate files or validate cached byte-offset indexes. Disk BM25/ANN are not loaded by the interactive Navigation runtime; offline Evaluation remains available.
- ANN query-time loading checks mapping shape and point bounds without re-hashing complete mapping/payload files on each query. ANN source/append paths no longer compute full-corpus SHA-256 fingerprints or reread the active Embeddings JSONL solely to compare prefix/suffix hashes.
- Chunk/item values and local generation files are not rewritten by Navigation initialization or search.
- Source IDs, generation IDs, category/subcategory metadata and structural parsing checks remain. Patch concurrency SHA-256 and Asset artifact provenance are separate controls and are intentionally not removed by the Knowledge indexing optimization.
