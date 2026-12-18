# CRazy AI

**CRazy AI** is a Windows-native, Rust-first AI execution platform and a ground-up Set Database project.

The goal is not to wrap a model server and call it a runtime. CRazy AI will own the execution control plane, memory and weight placement policy, scheduling, KV lifecycle, observability, and eventually the database that coordinates its Agents and knowledge workspace.

## Model assignments

The model used for inference and the model used to embed the existing Knowledge Base are separate choices with separate compatibility requirements.

| Responsibility | Selected model | Policy |
|---|---|---|
| CRazy AI Runtime Core inference | **Qwen4-35B-A3B (Q4_K_M, 3 GGUF shards)** | Selected primary generation model for `crazy-ai/runtime-core`. Backend integration, model-format compatibility, memory placement, and hardware feasibility must still be validated independently. |
| Existing CRAI Knowledge Base embeddings | **Existing Qwen embedding model (Qwen3-Embedding-0.6B)** | Keep using the embedding model that produced the current KB vectors. Do not replace it as a side effect of changing the Runtime Core inference model. |

### Model separation and KB compatibility

- Qwen4-35B-A3B is the selected inference target for the `crazy-ai/runtime-core` branch. The existing local artifact is the Q4_K_M split GGUF at `D:\RYOMA-AI\Models\Qwen4-35B-A3B\Qwen4-35B-A3B-Q4_K_M-00001-of-00003.gguf`; all three shard files are required. This is a model-selection decision, not a claim that the new Runtime Core backend integration is complete.
- Model artifacts remain outside Git in the existing local model directory. Do not download another copy, move the existing weights into the repository, or commit model binaries as part of this selection change.
- The existing KB continues to use its established Qwen embedding model and current embedding pipeline.
- Do not regenerate, re-embed, normalize differently, or rebuild existing KB vectors merely because the inference model changes.
- Preserve the current embedding model revision/configuration, vector dimensions, preprocessing, and index compatibility as part of the existing KB contract.
- Inference-model changes and embedding-model/index changes are independent operations. Any future embedding migration requires a separately reviewed compatibility and migration plan.

## What we are building

### Inference Runtime
- Model discovery, capability negotiation, load/unload lifecycle, and request ownership.
- GGUF metadata and tensor inventory, file-backed weight mappings, and bounded prefetch.
- Host RAM / pinned RAM / VRAM residency planning; pinned host allocations are charged against both pinned capacity and total host RAM.
- Layer-scoped MoE Expert identity, verified tensor-range manifests, hot-set residency planning, and future heterogeneous CPU/GPU execution coordination.
- Priority scheduling, continuous-batching policy, chunked prefill, decode fairness, and backpressure.
- Paged KV ownership, prefix reuse, tiered KV, and explicit eviction.
- Model-gated MTP/speculative decoding, streaming, cancellation, and telemetry.
- Replaceable execution backends. llama.cpp is the first compatibility backend; native kernels require profiling and parity tests.

### Set Database
A persistent Set-oriented database, not a serialized HashSet:
- Stable Set/Element identity and set algebra.
- Relationships, adjacency, compact ID sets, bitmaps, and posting lists.
- Metadata, full-text, filtered, and vector/ANN retrieval.
- Immutable knowledge and experience records with explicit provenance, lifecycle, and taxonomy links.
- Bounded page/block readers, cache, and streaming I/O.
- Transaction, recovery, snapshot, and compaction semantics remain subject to owner approval before the physical storage format is implemented.

### Cognitive Workspace retrieval

The request pipeline combines bounded candidates from the durable Set Database and the existing CRAI Knowledge Base, then sends them through a request-isolated Elasticsearch Cognitive Workspace for evidence fusion and ranking before bounded context assembly for Qwen4 inference. The model's pretrained knowledge remains in its weights; CRazy AI does not attempt to extract or copy all latent pretrained knowledge into Set Database. Set stores curated, attributable knowledge and verified experience that supplements the model.

The existing KB continues to use Qwen3-Embedding-0.6B and its current vector/index contract. Elasticsearch request-scoped evidence must use isolated temporary namespaces and must never mutate existing KB indices. The Rust retrieval contracts are in [cognitive.rs](runtime-core/src/cognitive.rs); the architecture and adapter requirements are in [COGNITIVE_WORKSPACE_RETRIEVAL.md](docs/engineering/COGNITIVE_WORKSPACE_RETRIEVAL.md).

Current implementation is the orchestration contract only. Concrete Set/KB adapters, Elasticsearch temporary-workspace adapter, token-budgeted ContextAssembler, WorkingSetManager-to-inference lifetime integration, and Qwen4 backend integration remain incomplete.

## Experience Learning
CRazy AI accumulates verified outcomes from its own problem-solving work. This is experience learning, not automatic model-weight training:
- Reader retrieves existing Knowledge and Experience before an Agent acts.
- Solver performs the task and captures observations, actions, and outcome.
- Validator distinguishes attempted, observed, reproduced, and regression-verified results.
- Writer links accepted Experience to a deliberately shallow taxonomy (for example, `Rust -> Memory`) using a compact ID-range Navigation Catalog.
- Conflicts are ranked through repeated review plus evidence/reproducibility scoring; lower-ranked history is preserved. A monthly maintenance pass reviews duplicates, stale records, links, and derived indexes.
- Exact write payloads are frozen and shown in an approval UI before persistence. Per-request LLM context lives in a bounded, ephemeral Rust Working Set, not in durable Set DB records or Elasticsearch scratch indexes.

See [the Experience Learning architecture](docs/engineering/SET_DATABASE_EXPERIENCE_LEARNING.md), [the Navigation Catalog proposal](docs/engineering/SET_DATABASE_NAVIGATION_CATALOG.md), and [the Runtime reference matrix](docs/engineering/CRAZY_AI_RUNTIME_REFERENCE_MATRIX.md).

### CRAI compatibility and migration
The Set Database will ultimately replace SQLite and Elasticsearch responsibilities only after read/write parity, recovery, performance, and rollback acceptance. Existing Item, Chunk, Generation IDs, embeddings, BM25, HNSW, Navigation, and provenance semantics are compatibility requirements. No re-embedding and no destructive cutover.

## Reference engineering

We selectively study and adopt ideas from:
- **Strata**: MoE host/GPU split, adaptive expert residency, CPU/GPU overlap, conversation-slot retention, MTP, long-context KV, chunked prefill, and kernel parity discipline.
- **llama.cpp**: GGUF compatibility, mmap, quantized execution, and first backend integration.
- **vLLM**: PagedAttention, continuous batching, prefix caching, and chunked prefill.
- **SGLang**: RadixAttention and reusable prefix state for agentic workloads.
- **TensorRT-LLM**: in-flight batching, KV pool management, and eviction policy.
- **ExLlamaV3**: consumer-GPU quantization and speculative decoding comparisons.
- **KTransformers**: heterogeneous CPU/GPU MoE execution.

We adopt architecture and algorithms, not unreviewed source dumps. Any source reuse requires license/provenance review. Reference performance numbers are not assumed to apply to CRazy AI or its hardware.

## Platform

- Windows 11 x64, native execution.
- Rust-first implementation.
- Target hardware: Ryzen 9 7950X3D, RTX 4070 SUPER 12 GB, 64 GB RAM.
- No Docker, Linux, WSL, or general-purpose PowerShell installer/bootstrap/build/test scripts.
- No model downloader is required for the selected Qwen4 artifact; use the existing local three-shard GGUF set. Model download/load is not part of source configuration changes.
- Keep bin/crai.ps1 as the compatibility launcher for established CRAI commands.
- Do not commit model weights, Knowledge corpora, generated indexes, or machine-specific runtime data.

## Engineering rules

- Correctness before optimization; every kernel optimization needs parity coverage.
- Measure working set, committed/pinned memory, VRAM, transfer latency, and page faults.
- Distinguish policy plans and reservations from actual physical residency.
- Keep queues, buffers, caches, and in-flight transfers bounded.
- Cancellation and shutdown must release owned resources.
- Never assume all MoE architectures, quantization formats, or MTP layouts are interchangeable.
- Keep SQLite/Elasticsearch and existing Knowledge artifacts intact until migration acceptance.
- Treat LLM output as a candidate, not verified knowledge; only evidence-backed experiences may be promoted.
- Keep model weights, canonical knowledge records, experience records, and derived indexes independently versioned.

## Current implementation

The isolated runtime-core crate now contains backend-neutral contracts, RAII resource reservations, paged-KV metadata ownership, model lifecycle, a bounded priority scheduler, a RuntimeCore coordinator, a bounded GGUF metadata/tensor-directory reader with architecture/MoE/MTP descriptor extraction, a Windows read-only, windowed mmap WeightManager that aligns each requested byte range to the OS allocation granularity, maps only that view, and retains section/view ownership for the region lifetime while denying write/delete opens, an event-owned transfer staging coordinator, an expert hot-set planner with peer-residency exclusion, a prefill/decode iteration planner with reserved prefill capacity, an LRU conversation-slot manager, a multi-tier placement planner, and normalized runtime telemetry. RuntimeCore coordinates admission, backend lifecycle, cancellation, in-flight ownership, and request telemetry. These are control-plane and memory-lifetime primitives, not tensor kernels or a production inference engine. GGUF tensor byte extents are computed for a pinned subset of GGML types; known payload ranges are checked for overlap, while unknown/newer formats remain explicitly unknown rather than guessed. Tensor payloads are not yet connected to GPU execution.

The Windows runtime now also includes a model-independent ExpertDispatchCoordinator: backend adapters can submit layer-scoped Router selections, update the Expert hot-set planner atomically, receive a bounded residency plan, and map current active Experts from the file-backed tier independently of hot-cache promotion. Cache-resident mapping is separately gated by the residency plan. A bounded priority/deduplicating ExpertPrefetchScheduler now manages predicted Expert work without spawning workers. Windows HostStagingBuffer provides budgeted pageable RAM copies and retains their ownership through TransferLease completion; it does not claim to pin memory or submit DMA. These are backend integration contracts, not a concrete model Router or GPU offload engine. Remaining work is a verified model-specific tensor manifest adapter, bounded Host/pinned staging, llama.cpp/native adapter parity, backend-backed KV allocation, and real CUDA event/transfer integration. The Windows-only ExpertWeightReader now resolves one verified manifest tensor at a time into a bounded WeightManager window; it validates model-file size against the manifest and keeps each mapped view alive through RAII. See [MoE Expert Weight Residency](docs/engineering/EXPERT_WEIGHT_RESIDENCY.md). The Experience Learning, Navigation Catalog, approval UI, monthly maintenance, and full Agent integration remain incomplete. The first bounded Rust WorkingSetManager slice is implemented: request-scoped buffers, per-request/manager-wide RAM and spill quotas, spill fallback, streaming reads, and Drop-based cleanup. Context cache, ContextAssembler, Windows ACL enforcement, crash scavenging, OS memory telemetry, and RuntimeCore integration remain future work. See [WorkingSetManager implementation](docs/engineering/WORKING_SET_MANAGER.md).

See [log.txt](./log.txt) for the current implementation and verification record.


### Pinned Host memory contract

- Added a backend-provided `PinnedHostMemoryProvider` contract and RAII `PinnedHostBuffer`. A concrete provider must use the selected backend's supported page-locked allocation/registration API; Windows `VirtualLock` is not treated as CUDA-pinned memory.
- Pinned allocations reserve both total Host RAM and Pinned Host RAM before allocation. Provider allocation lifetime and both budget charges remain held while any Arc owner or submitted transfer retains the buffer.
- The generic H2D retention helper reserves transfer capacity and keeps the pinned source alive without submitting DMA. The context-aware `submit_host_to_device` path additionally retains the destination allocation and context until the adapter's completion event is confirmed.
- A fake provider exercises ownership and accounting contracts only; actual CUDA pinning, DMA, event polling, and D2H support remain unimplemented.


### CUDA context, transfer, and shutdown lifecycle

- `CudaContextOwner` / `CudaContext` and `CudaDeviceAllocationOwner` / `CudaDeviceBuffer` bind each device allocation to one context identity. Each live context is bound to one transfer-adapter instance; the context tracks live device-buffer owners and atomically rejects new allocations after shutdown begins.
- Device-buffer field drop order releases the native allocation before decrementing the live-allocation count and before releasing the retained context owner.
- H2D validates adapter/context identity and destination capacity. The transfer coordinator retains the adapter/event-stream owner, pinned Host source, and destination allocation/context until event completion is reconciled.
- `TransferCoordinator::begin_shutdown` closes transfer admission. A racing unsubmitted lease cannot be promoted to a submitted transfer after the shutdown gate closes. Submitted records self-retain coordinator state until completion; if the final external owner disappears, resources are intentionally leaked rather than freed while DMA may still be active. `CudaShutdownCoordinator` enumerates retained CUDA transfer records and waits each event itself, including detached transfers, then waits for any remaining non-CUDA transfer records to be reconciled by their own watchers. Timeout never frees uncertain resources.
- `CudaShutdownCoordinator` owns a context-scoped `TransferCoordinator` and provides the ordered barrier: close transfer admission, close device-allocation admission, stop backend submissions, wait for transfer-event reconciliation, wait for every device buffer to drop, then synchronize the native context. After a successful report, the caller drops all remaining context/adapter owners; native context destruction occurs with the final owner.
- `finish` drains CUDA events through their retained adapter/event resources. Other transfer backends must keep their own completion watchers running concurrently. A timeout preserves ownership and permits retry after outstanding work is resolved.
- Fake-adapter source tests cover admission races, event-drain waiting, live-allocation timeout, context allocation rejection, and ordered shutdown. Tests remain unexecuted. This remains a lifecycle contract, not a concrete CUDA runtime/stream/allocator implementation.

The process-level `PinnedHostMemoryManager` owns the shared `ResourceBudget` and provider. Each pinned allocation remains independently reference-counted and can outlive its originating request while an asynchronous transfer owns it.
