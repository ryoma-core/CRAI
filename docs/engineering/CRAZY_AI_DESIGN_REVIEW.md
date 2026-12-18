# CRazy AI Design Review: Decisions Requiring Owner Input

Date: 2026-12-18
Branch: `crazy-ai/runtime-core`
Status: Review requested before committing to irreversible storage/runtime architecture.

This document separates implementation defects from architectural choices. The runtime primitives are not yet a production inference engine, and the Set Database is not yet implemented.

## A. Decisions that need owner review

### 1. Set Database storage engine and commit model — highest priority

**Problem:** Stable IDs, set algebra, metadata, BM25/postings, ANN, relationships, crash recovery, and bounded memory all need one coherent persistence model. Implementing these independently risks incompatible identity, transaction, and compaction semantics.

**Proposed starting point:** append-only WAL + immutable data segments + atomic manifest publication + background compaction. Use bounded page/block readers and a bounded cache. Keep a single writer initially and allow concurrent snapshot readers. This avoids in-place page mutation as the first milestone and makes crash recovery/shadow reads easier to reason about.

**Owner decision required:**
- Is single-writer / multi-reader acceptable for the first production version?
- What durability contract is required: acknowledge only after durable flush, or allow configurable relaxed durability?
- Is the database intended to be one local workspace per machine, or must multiple processes write concurrently?

### 2. Set / Element identity and compatibility contract — highest priority

**Problem:** The database must preserve existing Item, Chunk, Generation IDs and provenance. A new internal ID scheme must not silently replace externally meaningful identities.

**Proposed rule:** retain source-system IDs as stable external keys; assign internal compact IDs for postings/bitmaps/ANN; maintain a durable bijective mapping with generation/version metadata. Never reuse an internal ID while any snapshot or segment can still reference it.

**Owner decision required:** Should Set and Element be first-class entities with explicit membership records, or should a Set be a named immutable/mutable collection over globally identified Elements?

### 3. Vector index and embedding fidelity — highest priority

**Problem:** Existing embeddings must not be regenerated or silently quantized. ANN recall and vector byte representation are part of migration parity.

**Proposed rule:** import original vector bytes and metadata unchanged first. Add an exact-search oracle and ANN shadow index. Treat any vector quantization/compression as a separate opt-in derived artifact with explicit version and recall acceptance threshold.

**Owner decision required:** Is exact preservation of original embedding bytes a hard requirement, or is preserving numeric values after lossless format conversion acceptable? What minimum ANN recall is acceptable versus exact top-k?

### 4. Runtime backend boundary

**Problem:** An HTTP llama.cpp server adapter is easier to integrate, but it cannot fully own model mapping, KV allocation, expert placement, CUDA events, or scheduling. A native library adapter offers more control but creates FFI, ABI/version, and process-lifecycle complexity.

**Proposed staged path:** first build a capability-honest HTTP adapter for generation/streaming/cancellation and baseline telemetry; separately define a native adapter contract for memory/KV/expert operations. Do not advertise unsupported capabilities. Avoid coupling RuntimeCore to llama.cpp-specific types.

**Owner decision required:** Is a local llama.cpp server acceptable as the first working inference backend, or must the first backend be in-process/native from day one?

### 5. MoE expert identity and topology

**Current design risk:** `ExpertCachePlanner` keys experts only by `u32 expert_id`. Real MoE models generally have experts scoped by layer. The same local expert index can occur in many layers, so a bare ID can collide and produce incorrect residency accounting.

**Proposed correction:** use a stable key such as `(layer_index, expert_index)`, with byte size and tensor ranges sourced from a verified architecture-specific GGUF/model adapter. Do not infer routing layout from filenames or assume all MoE architectures share one layout.

**Owner decision required:** Approve layer-scoped expert identity as the canonical key before adding model-specific expert routing and placement.

### 6. Memory ownership and OS page cache

**Problem:** mmap-backed weights, explicit host cache, pinned staging buffers, and OS file cache can all represent overlapping physical pages. Counting each as independent committed RAM can overstate usage; ignoring them can understate pressure.

**Proposed rule:** separate virtual mapped bytes, resident working-set bytes, committed/private bytes, pinned bytes, and device allocations in telemetry. Do not claim mmap means the whole model is resident. Avoid duplicating mapped weight pages into an explicit host cache unless measurements justify it.

**Implementation direction:** use the immutable model file with Windows demand-paged mmap as the canonical cold tier, and bounded pinned staging for explicit device transfers. Do not duplicate mmap-backed pages into an explicit pageable Host RAM cache until measurements justify it. This is a provisional implementation direction, not a claim that page residency or latency is already measured.

### 7. Experience learning and Writer authority

**Problem:** Agent-generated conclusions can be wrong, environment-specific, duplicated, sensitive, or contradicted by later evidence. Automatically writing every successful-looking answer into durable Knowledge would poison future retrieval.

**Proposed rule:** distinguish canonical Knowledge from task Experience. A task creates a candidate Experience with environment, observations, actions, outcome, evidence references, applicability, verification level, and lifecycle state. Validator determines whether the candidate is supported. Writer links accepted Experience to existing Categories and Knowledge Elements, preferring reuse over new taxonomy branches. Conflicts and supersession are explicit; no silent overwrite.

**Owner decision required:**
- Which verification levels may be persisted automatically, and which require approval?
- Can Writer create new Categories automatically, or must taxonomy expansion be approved?
- Should routine Experience records be private to the local workspace by default, with promotion to shared Knowledge requiring approval?

### 8. Taxonomy depth and Navigation Catalog

**Owner direction:** Keep the taxonomy deliberately shallow, normally one top-level category plus one subcategory (for example, `Rust -> Memory`). Do not represent every implementation detail as another nested category.

**Proposed rule:** maintain a compact, generated Navigation Catalog that maps category/subcategory names to stable Element ID ranges. The LLM reads this small file, chooses a likely range, and asks Set DB to resolve bounded candidates. The catalog is a routing hint tied to a manifest generation, not the authoritative identity store. IDs never move merely to keep ranges contiguous; categories may own multiple ranges.

### 9. Conflict scoring and monthly maintenance

**Owner direction:** When experiences conflict, run additional reasoning/review passes and rank candidates by a verification score. Run a self-maintenance process at least monthly.

**Required guardrails:** repeated outputs from the same model are correlated, not independent proof. Score evidence strength, reproducibility, review-pass consistency, environment applicability, and provenance separately. Preserve lower-ranked or scope-specific experiences. Monthly maintenance may rebuild derived indexes and generate duplicate/merge/staleness proposals, but must not silently delete or rewrite canonical records.

### 10. Exact approval payload

**Owner direction:** The Agent requesting a write must explain the request and show the exact content to be stored in an approval UI.

**Proposed rule:** freeze the payload, compute a digest, display that exact payload and its destination/evidence/diff, and commit only the same frozen bytes after approval. Any edit invalidates approval and requires a new review.

### 11. Ephemeral Working Set versus Elasticsearch

**Problem:** Prompt context is temporary and must not become durable knowledge. Elasticsearch is a search/indexed workspace, not an efficient per-request scratch buffer.

**Owner-approved direction:** keep current Elasticsearch data intact during migration and use a separate bounded Rust WorkingSetManager. Its first implementation now provides request-owned buffers, per-request/process RAM quotas, optional quota-limited spill files, streaming reads, and Drop-based request cleanup. The in-memory tier uses ordinary Rust allocations; Windows manages virtual-memory paging and Pagefile policy. CRAI does not manipulate Pagefile.sys directly. The spill tier is explicit and used when CRAI RAM quotas are exhausted. LRU/TTL ContextCache, lease-aware cross-request eviction, ContextAssembler, Windows ACL enforcement, startup stale-file scavenging, and RuntimeCore integration remain incomplete. Do not claim secure erasure from ordinary file deletion.

### 12. Evidence, retention, and privacy boundary

**Problem:** Logs and task artifacts can contain credentials, tokens, personal data, proprietary source, or data the agent was only permitted to read temporarily. Persisting raw evidence without controls creates a data-leak and retention risk.

**Proposed rule:** store redacted evidence references, not unrestricted raw transcripts by default. Attach source, access label, retention policy, and content digest. Separate permission to read a source from permission to persist its content. Support tombstones and audit history for authorized removal.

**Owner decision required:** define default retention for raw evidence, candidate Experiences, and accepted Experiences, plus the approval boundary for external-source persistence.

### 13. Experience capture, approval, and maintenance are not implemented

The shallow taxonomy, Navigation Catalog generation, conflict scoring, monthly maintenance, exact-payload approval UI, and Agent-facing Experience workflow remain design requirements. The first bounded WorkingSetManager request-arena/spill slice is implemented, but it is not yet integrated into RuntimeCore or Agent execution.

## B. Implementation risks found during source review

1. **GGUF type coverage is intentionally incomplete.** Unknown GGML types have no trusted byte length. A model containing an unknown type cannot receive full tensor-range validation or safe tensor-region mapping until that type's layout is reviewed.
2. **Tensor overlap validation now covers known extents only.** An unknown-sized tensor can still overlap a known tensor because its end offset is unknowable. This must remain a hard limitation, not silently treated as validated.
3. **Layer-scoped expert identity, manifest-backed reads, and Router dispatch contract are implemented.** `ExpertCachePlanner` uses `(layer_index, expert_index)`; `ExpertWeightManifest` validates supplied file ranges; Windows-only `ExpertWeightReader` checks manifest/file-size parity and maps one exact registered tensor range through `WeightManager`. `ExpertDispatchCoordinator` accepts backend-provided route IDs, atomically updates hotness observations, and gates tensor mapping on an opaque residency plan. Model-specific tensor-name extraction, actual Router integration, staging, and physical offload remain unimplemented.
4. **WeightManager now maps bounded windows.** It creates a read-only section for the file and maps only requested, allocation-granularity-aligned views. This avoids reserving one whole-file view, but there is still no page-fault/working-set feedback loop and no claim that mapped pages are resident.
5. **CUDA transfer ownership is now context-aware, but still adapter-only.** `CudaDeviceBuffer` binds a backend allocation to a reference-counted context owner; H2D transfer records retain both the pinned source and destination/context until event completion. Adapter/context identity and destination capacity are checked before submission. Submission is marked before entering the adapter so no fallible bookkeeping transition remains after DMA may have been queued. An adapter error must guarantee no DMA was queued or drain/reconcile before returning. No concrete CUDA API, stream, event, allocator, or device-reset path exists yet.
6. **KV cache is metadata ownership only.** No device allocation, paged attention kernel, prefix-cache backend bridge, or spill path exists yet.
7. **BatchPlanner is a policy planner only.** It does not perform continuous batching or guarantee backend scheduling behavior.
8. **Telemetry is partly backend supplied.** Memory, KV, transfer, and expert counters are not yet connected to real Windows/CUDA measurements. WorkingSetManager counters represent CRAI reservations, not physical residency, process commit, or Windows working-set size.
9. **WorkingSetManager is a first slice only.** Request-owned buffers, RAM/spill quotas, streaming reads, and request teardown are implemented. Cache leases, Windows ACL enforcement, crash scavenging, and RuntimeCore integration remain open.
9. **Experience capture, validation, Writer, and persistence are not implemented.** The new experience-learning document is a logical architecture specification, not a working self-learning subsystem.
10. **No source has been compiled or tested after these edits.** Rust formatting, compilation, tests, and Clippy remain unverified because CI/validation was intentionally not run.

## C. Work that can proceed without owner decisions

- Complete static source review and reduce unsafe/unchecked boundaries.
- Add model-independent GGUF descriptor/range APIs without guessing unknown quantization layouts.
- Implement the Qwen4-specific tensor-name adapter only after inspecting the exact GGUF metadata and supported backend layout.
- Add Windows page-fault/working-set feedback and bounded telemetry for windowed mapping.
- Define backend conformance tests using a fake backend before integrating a real engine.
- Specify Set Database invariants and crash-state diagrams, but defer on-disk format and transaction semantics until section A decisions are confirmed.
- Implement Experience candidate schemas, validation policy contracts, shallow taxonomy and Navigation Catalog generation, conflict scoring, approval-payload contracts, and bounded WorkingSetManager without selecting the physical persistence format.

## D. Explicit non-goals during this review

- No CI, Cargo fmt/check/test, or Clippy execution.
- No CRAI runtime launch, model loading, Knowledge sync, migration, re-indexing, or database mutation.
- No changes to master, existing SQLite/Elasticsearch data, embeddings, model weights, or the compatibility launcher.
- Qwen4-35B-A3B Q4_K_M is the selected inference artifact. The Runtime Core must still parse and validate the actual GGUF architecture, tensor names, quantization types, and expert layout before enabling model-specific routing or offload.

## E. Experience Learning specification

See [SET_DATABASE_EXPERIENCE_LEARNING.md](./SET_DATABASE_EXPERIENCE_LEARNING.md) for the shallow taxonomy, ID-range Navigation Catalog, conflict scoring, monthly maintenance, exact-payload approval, ephemeral Working Set, safety boundaries, and implementation sequence.

The design intentionally describes accumulated verified problem-solving experience. It does not propose bulk document training or automatic modification of LLM weights.


## F. Windowed WeightManager implementation update

The whole-file view has been replaced by per-region Windows views. `MappedFile` owns the read-only file and section handles; `WeightManager::region` maps only the requested range after aligning its base offset to the OS allocation granularity. `MappedRegion` owns a shared RAII view and exposes only the requested subrange. The section/file remains alive until the final region clone drops. This is a virtual-address-space and view-lifetime improvement, not proof of physical residency or a page-fault optimization. Windows tests are authored but remain unexecuted.


## G. Expert manifest-to-mapping bridge update

Added Windows-only `runtime-core/src/expert_store.rs`. The reader binds one verified manifest to one canonical model path, validates the actual file length at construction, and maps an exact tensor range by `(ExpertId, tensor_name)`. It maps one tensor at a time and returns an RAII-owned `MappedExpertTensor`; outstanding views remain valid if the manager mapping reference is released. This is a file-read bridge only. No architecture-specific tensor naming, Router output, staging allocation, CUDA transfer, or backend execution was added. Source-level tests are authored but unexecuted.


## H. Router-to-Expert dispatch contract update

Added `runtime-core/src/expert_dispatch.rs`. The coordinator registers manifest Experts with the hot-set planner using aggregate validated tensor bytes, accepts layer-scoped Expert IDs from a future backend Router adapter, validates complete route batches before mutation, deduplicates repeated IDs per route batch, and atomically publishes updated planner state. It returns an opaque plan and only allows tensor mapping for Experts in that plan. This is the integration seam, not an implementation of model Router logic or a physical offload path. Tests are authored but unexecuted.


## I. Active route availability versus hot-cache residency

The Expert dispatch contract now keeps the current Router batch's active Expert IDs separate from the cache planner's selected hot set. A valid active Expert must always be readable from the file-backed weight tier, even on its first observation or when it does not fit in the cache budget. `map_routed_tensor` is gated by the current route batch; `map_cached_tensor` is gated by the residency plan. Cache admission must never become an execution-availability gate.


## J. Expert prefetch queue and pageable Host staging

Added a bounded `ExpertPrefetchScheduler` with priority/FIFO ordering, byte/item limits for queued and in-flight work, deduplication across queued and in-flight Experts, cancellation, RAII work leases, and protection against large-item head-of-line blocking. It remains a policy queue and does not spawn workers.

Added Windows-only `HostStagingBuffer` backed by pageable `Vec<u8>` memory and `ResourceBudget`. The transfer-retention helper passes an `Arc` into `TransferCoordinator`, retaining the staging bytes and their budget lease until completion. This is not pinned allocation and does not submit DMA. Pinned memory and actual backend transfer remain blocked on backend-specific APIs and completion semantics.


### Pinned Host memory and asynchronous transfer boundary

- Added a backend-owned pinned-memory provider interface and RAII buffer. Budget is charged against both Host RAM and Pinned Host RAM before allocation; provider allocation failure rolls back the reservation.
- Pinned source memory can be retained by the existing transfer coordinator until an adapter confirms completion. Dropping a submitted transfer lease detaches it but does not release its retained resource.
- No claim of real CUDA page locking or DMA is made. A concrete backend adapter still must implement allocation/registration, stream submission, completion events, error recovery/drain, and D2H behavior. Windows VirtualLock is not an interchangeable CUDA pinning implementation.


### CUDA H2D transfer contract

- Added an adapter contract for asynchronous H2D submission, opaque device/event handles, and completion polling/waiting.
- Pinned source ownership is coupled to TransferCoordinator. The source remains retained until the backend event confirms completion; abandoning an in-flight tracked transfer detaches rather than frees the source record.
- Submission errors must guarantee no queued DMA, or the adapter must drain/reconcile before returning. Concrete CUDA integration, device allocation lifecycle, streams/events, D2H, and error recovery remain pending.
- The fake adapter validates host-side lifetime/accounting only; it is not evidence of CUDA runtime integration or physical pinning.

The process-level `PinnedHostMemoryManager` now owns the shared `ResourceBudget` and provider, while each allocation remains an independently reference-counted buffer so asynchronous transfer ownership can outlive its originating request.


## K. CUDA context and transfer endpoint ownership update

The H2D ownership contract now models the native CUDA context and device allocation as owned resources rather than a copyable integer token. The destination allocation is associated with a stable context identity, and the adapter must report the same identity. The transfer coordinator retains a composite owner for the adapter/event-stream owner, source, and destination through completion reconciliation. Adapter-owned event/stream resources are dropped before the destination allocation, and device allocation destruction precedes context-owner destruction. If a tracked transfer is dropped while submitted, the coordinator keeps the composite owner detached until explicit completion reconciliation.

This closes the host-side lifetime gap where pinned source memory could survive while the destination allocation or CUDA context was torn down. It does not prove that a future adapter correctly implements native CUDA destruction, stream synchronization, or event semantics. Source-level fake tests were added but remain unexecuted.

## L. Ordered CUDA shutdown and drain lifecycle

The Runtime Core now has explicit admission and drain barriers rather than relying on object Drop order alone. Transfer admission closes atomically; a previously reserved but not-yet-submitted lease cannot cross the shutdown boundary. Submitted transfer records self-retain coordinator state until completion, so loss of the final external owner leaks unresolved resources safely instead of freeing memory during possible DMA. The context independently rejects new device-buffer registrations, counts live allocations, and binds one live adapter instance to its lifetime. The adapter shutdown gate must serialize against in-progress backend submissions and is idempotent so a partial shutdown can be retried.

The shutdown coordinator enumerates retained CUDA transfer resources and waits each tracked or detached event through its originating adapter, then waits for any remaining non-CUDA transfer records to be reconciled by their own completion watchers. It next waits for all registered device buffers to release their native allocations and only then asks the adapter to synchronize the native context. Timeouts preserve ownership and can be retried. After a successful report, the caller drops all remaining context and adapter owners; the native context is destroyed by its final owner.

The shutdown coordinator discovers retained CUDA transfer resources through the typed transfer registry and waits each event through its originating adapter, including detached transfers. Other transfer-resource types still require their own completion watcher. No concrete CUDA runtime, stream, event, allocator, reset, or model execution path has been added.
