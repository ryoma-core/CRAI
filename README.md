# CRazy AI

**CRazy AI** is a Windows-native, Rust-first AI execution platform and a ground-up Set Database project.

This branch is the experimental engineering track for evolving the current CRAI application into a system whose inference runtime, memory policy, and data engine are controlled by the project itself.

The long-term objective is not to wrap existing products forever. It is to build the runtime and database that CRAI actually needs, validate them against real workloads, migrate the existing application safely, and retire replaced infrastructure only after the new components prove equivalent or better.

## Project objectives

### 1. Build the CRazy AI Inference Runtime

Own the lifecycle and execution policy around local language models:

- Model discovery, loading, unloading, and lifecycle isolation.
- GGUF model metadata and tensor layout inspection.
- Memory-mapped weight access and controlled page residency.
- CPU/GPU placement, transfer policy, prefetching, and memory budgets.
- Tokenization, prompt preparation, sampling, and streaming generation.
- Request scheduling, batching, cancellation, fairness, and backpressure.
- KV-cache allocation, reuse, eviction, and per-request accounting.
- Runtime telemetry for token throughput, TTFT, latency, RAM, VRAM, CPU, and GPU.

The first implementation may use llama.cpp as a replaceable execution backend while CRazy AI builds its own orchestration and resource-management layers. Replacing tensor kernels is a separate decision that must be justified by profiling and correctness tests.

### 2. Build the Set Database

Create a purpose-built persistent database whose core data model and query operations are based on sets and relationships.

The Set Database is intended to become the primary data platform for CRAI. Its design must cover:

- Persistent Set and Element identity.
- Membership, union, intersection, difference, symmetric difference, and subset operations.
- Relationship and adjacency representation.
- Compact ID sets, bitmap/bitset structures, and posting lists.
- Metadata and property indexes.
- Full-text inverted indexes and filtered retrieval.
- Vector/ANN integration without changing existing embedding semantics.
- Transactions, concurrency control, WAL, crash recovery, snapshots, and compaction.
- Page/cache management, bounded reads, streaming writes, and memory budgets.
- Stable IDs, schema evolution, provenance, and migration tooling.

A Set Database is not simply a hash set saved to disk. It must provide durable storage, predictable query semantics, concurrency safety, recovery guarantees, and the retrieval capabilities CRAI currently depends on.

Tensor weights are not ordinary Set records. Large model tensors require aligned, contiguous, high-throughput access. The database may manage tensor metadata, ownership, residency, and references, while the Weight Manager controls the actual tensor payloads and their memory mapping.

### 3. Replace existing database infrastructure safely

The target is to replace the current SQLite and Elasticsearch data responsibilities with the Set Database, not to add a second permanent database beside them.

Replacement is staged:

1. Inventory every SQLite and Elasticsearch responsibility and its callers.
2. Define the Set Database data model and compatibility contract.
3. Implement persistence, transactions, indexes, recovery, and query primitives.
4. Import representative existing data into an isolated test database.
5. Run read-parity, write-parity, consistency, recovery, and performance tests.
6. Run shadow reads and compare results against the existing stores.
7. Introduce controlled migration with checkpoints and rollback.
8. Switch CRAI consumers only after acceptance criteria pass.
9. Retire SQLite/Elasticsearch responsibilities only when no required caller or data path depends on them.

Do not remove or reset the current stores merely because a Set Database prototype exists. The old system remains the reference implementation until migration is proven.

## Existing CRAI compatibility requirements

CRazy AI starts from the real CRAI workload. Existing functionality is not disposable scaffolding.

Preserve and account for:

- Knowledge Item, Chunk, and Generation identity and semantics.
- Existing embedding vectors and the embedding model that produced them.
- Existing BM25 and HNSW artifacts and their current dimensions/configuration.
- Navigation, provenance, source filtering, and retrieval behavior.
- Agent execution, task coordination, workspace isolation, and evidence handling.
- Asset Agent and Game E2E integration contracts where they remain in scope.

**Do not re-embed the existing Knowledge corpus as part of this project.** The existing embedding model and generated vectors are fixed compatibility inputs. A new inference LLM does not require changing the embedding model.

Existing data must remain unchanged during initial runtime and Set Database development. Migration must be additive, verifiable, checkpointed, and reversible.

## Target architecture

```text
                         CRazy AI
                            |
             +--------------+--------------+
             |                             |
       Inference Runtime               Set Database
             |                             |
      +------+------+              +-------+--------+
      |      |      |              |       |        |
   Model  Weight  Request        Set/ID  Indexes  WAL/Recovery
  Engine Manager Scheduler       Engine  Search
      |      |      |              |       |        |
      +------+------+-------------+-------+--------+
                     |
              CRAI Compatibility
                     |
       Knowledge / Navigation / Agents
       Asset Agent / Game Integration
```

### Main engineering components

| Component | Responsibility |
|---|---|
| Inference Runtime | Model execution lifecycle, request scheduling, streaming, cancellation |
| Model Backend | Initial llama.cpp adapter; future backends behind a stable interface |
| Weight Manager | mmap, tensor metadata, residency, prefetch, CPU/GPU placement |
| Memory Manager | RAM/VRAM budgets, cache accounting, pressure handling |
| CPU Execution Layer | Windows-native CPU kernels and measured AMD Zen 4 optimizations |
| GPU Execution Layer | NVIDIA CUDA backend integration and transfer scheduling |
| Set Database | Durable Set-oriented data model and query engine |
| Set Index Engine | Bitmap, posting-list, inverted, relationship, and vector index support |
| Storage Core | Pages, WAL, transactions, recovery, compaction, snapshots |
| CRAI Compatibility Layer | Existing application APIs and staged migration adapters |

## Platform and implementation rules

- **Required platform:** Windows 11 x64, native execution.
- **Primary language:** Rust.
- **Primary CPU target:** AMD Ryzen 9 7950X3D (Zen 4, 16 cores / 32 threads).
- **GPU target:** NVIDIA GeForce RTX 4070 SUPER, 12 GB VRAM.
- **System memory baseline:** 64 GB RAM.
- Do not introduce Docker, Linux, WSL, shell scripts, or container-based runtime requirements.
- Do not add PowerShell installer/bootstrap scripts. The existing `bin/crai.ps1` command entry is retained as a compatibility launcher for established `crai start/stop/status/logs/sync` operations.
- New runtime and database functionality belongs in Rust components and their native CLI/API surfaces.
- Keep dependencies explicit and reproducible through Cargo manifests and lockfiles. Do not commit downloaded model weights, generated Knowledge corpora, or machine-specific runtime data.
- Benchmark before optimizing. Do not infer CPU/GPU bottlenecks from idle measurements or synthetic tests alone.
- Prefer explicit ownership, bounded buffers, cancellation-safe async tasks, and observable resource budgets.

## Development phases

### Phase 0: Branch and workload baseline
- Keep this work isolated from CRAI master.
- Inventory retained source, runtime contracts, and database responsibilities.
- Establish Windows build/test commands and baseline measurements.
- Record current behavior before replacing any implementation.

### Phase 1: Runtime architecture
- Define model/backend interfaces and lifecycle state machine.
- Define request, cancellation, streaming, and scheduler contracts.
- Specify RAM/VRAM accounting and failure behavior.
- Build a minimal runtime host without changing existing Knowledge data.

### Phase 2: Weight and memory management
- Inspect GGUF metadata and tensor placement requirements.
- Prototype mmap-backed access and bounded prefetch.
- Measure page faults, working set, private bytes, RAM pressure, and VRAM use.
- Add CPU/GPU placement policies based on measured workload behavior.

### Phase 3: Set Database core
- Specify on-disk format, IDs, page layout, and durability model.
- Implement WAL, transactions, recovery, and schema/version handling.
- Implement Set operations and compact ID-set representations.
- Add metadata, relationship, full-text, and vector retrieval capabilities required by CRAI.
- Test corruption handling, concurrent access, and crash recovery.

### Phase 4: CRAI data compatibility
- Map current SQLite and Elasticsearch concepts to Set Database records.
- Preserve Item/Chunk/Generation IDs and existing embedding vectors.
- Build import/export, verification, and rollback tooling.
- Compare old and new query results using real CRAI workloads.

### Phase 5: Controlled database replacement
- Enable shadow reads and consistency comparisons.
- Migrate one responsibility at a time.
- Switch consumers behind explicit compatibility interfaces.
- Validate restart, crash recovery, concurrency, retrieval quality, and performance.
- Retire old storage dependencies only after all acceptance gates pass.

### Phase 6: Runtime and database co-optimization
- Coordinate Weight Manager and Set Database cache budgets.
- Avoid RAM contention between model weights, KV cache, retrieval, and database pages.
- Apply backpressure across inference, retrieval, and Agent workloads.
- Benchmark end-to-end CRAI tasks, not isolated microbenchmarks alone.

## Acceptance criteria

A component is not complete because it compiles or because a benchmark looks impressive.

- Correctness and deterministic behavior are covered by automated tests.
- Persistent data survives process termination and simulated crashes.
- Transactions and recovery preserve database invariants.
- Memory use is bounded and observable under concurrent workloads.
- Runtime cancellation and shutdown release owned resources.
- CPU/GPU scheduling decisions are supported by measurements.
- Existing Knowledge identities, embeddings, and retrieval behavior remain compatible.
- Set Database results are compared with the current SQLite/Elasticsearch behavior before cutover.
- Migration has checkpoints, integrity verification, and a tested rollback path.
- Windows-native CI and local acceptance tests pass.

## Repository map

| Path | Purpose |
|---|---|
| `runtime-core/` | Backend-neutral Rust inference runtime primitives and isolated Cargo lockfile |
| `backend/` | Existing Rust CRAI backend and compatibility baseline |
| `asset-agent/` | Existing Asset Agent source and integration baseline |
| `frontend/` | Existing CRAI web interface, retained while still required |
| `game-e2e-sdk/` | Game integration and E2E contract baseline |
| `docs/` | Architecture and engineering references, including the runtime reference adoption matrix |
| `third_party/` | Small, reviewed dependency metadata and patches |
| `bin/crai.ps1` | Retained Windows CRAI command compatibility entry |
| `log.txt` | Current CRazy AI implementation and verification log |

## Runtime implementation status

The first isolated Rust runtime-core slice now exists under runtime-core/:

- Backend-neutral, object-safe inference adapter contract with explicit capability reporting.
- Shared cancellation flag and streaming event/statistics contracts.
- RAII resource reservations for Host RAM, Device VRAM, and pinned Host RAM.
- Fixed-capacity paged-KV metadata allocator with sequence leases and aligned shared-prefix references.
- Bounded priority scheduler with FIFO tie-breaking, bounded aging, cancellation, and queue telemetry.
- Model lifecycle state machine with operation IDs, stale-completion protection, and generation tracking.

This is deliberately not yet a production inference engine. It does not allocate CUDA memory, execute attention kernels, manage GGUF mmap pages, or mutate llama.cpp KV tensors. The existing backend RuntimeManager remains the current CRAI production path until an adapter is implemented and parity-tested.

The upstream design choices and adoption boundaries are recorded in docs/engineering/CRAZY_AI_RUNTIME_REFERENCE_MATRIX.md.

## Current status

This branch is the focused Windows-native CRazy AI engineering track. Repository cleanup is complete. The first isolated Runtime core contracts, resource-budget leases, and paged-KV ownership prototype have been added. Backend integration, native execution, Weight Manager, and Set Database implementation remain incomplete.

See [log.txt](./log.txt) for the active work record.
