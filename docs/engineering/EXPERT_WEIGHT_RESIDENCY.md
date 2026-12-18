# MoE Expert Weight Residency

Date: 2026-12-18  
Branch: `crazy-ai/runtime-core`  
Status: Generic metadata and residency-planning foundation implemented; model adapter and physical transfer path remain future work.

## Goal

Keep the complete model weights available without requiring every MoE Expert to reside in GPU VRAM simultaneously. Route-selected experts should be promoted through a bounded memory hierarchy, while cold experts remain available from the model weight file.

This is weight residency management, not moving inactive neural-network parameters into Set Database. Active and inactive Experts are all executable neural-network weights. Set Database stores explicit curated knowledge and verified experience, not model tensors.

## Intended hierarchy

1. **GPU VRAM:** shared layers and currently hot/active Expert tensors, within an explicit device budget.
2. **Host RAM / pinned staging:** optional bounded staging and recently used expert data. Pinned allocations count against both pinned and total host RAM budgets.
3. **File-backed weight store:** canonical read-only model weight file. Windows memory mapping and the OS file cache provide demand-paged access; mapping a file does not mean all its pages are resident.
4. **Set Database:** independent structured knowledge, facts, relationships, provenance, and validated Experience.
5. **Existing CRAI KB:** source documents, chunks, and the existing Qwen embedding/index contract. No re-embedding or mutation is implied.

The runtime must not count mapped virtual bytes as resident RAM. Telemetry must distinguish mapped address space, process working set, committed/private bytes, pinned host bytes, and device allocations.

## Request-time flow

- The model-specific adapter identifies expert tensor groups from verified architecture metadata and tensor names.
- Router output is translated to canonical `ExpertId { layer_index, expert_index }`. Bare expert indices are invalid because local indices can repeat across layers.
- The expert cache records access and produces a deterministic hot-set plan under the configured VRAM budget.
- A file-backed descriptor resolves the selected expert to exact, validated tensor byte ranges.
- A future backend adapter stages those ranges to VRAM and retains staging ownership until the CUDA/driver completion event confirms the transfer has ended.
- Cache eviction is allowed only when no active kernel/transfer lease references the expert allocation.
- If an expert is not resident, the backend must either fetch/stage it or execute it through a supported host path. It must never silently substitute unrelated data.

## Implemented in this slice

- `ExpertId` scopes identity by transformer layer and local expert index.
- `ExpertCachePlanner` now keys observations, peer-residency exclusion, snapshots, and placements by the layer-scoped identity.
- `ExpertWeightManifest` stores a model-adapter-supplied inventory of expert tensor names and absolute file byte ranges.
- Manifest registration rejects empty/unknown extents, duplicate tensor names, duplicate expert descriptors, overflow, and ranges outside the declared file size.
- The manifest does not guess model tensor naming conventions. A Qwen4-specific adapter must be based on the actual model architecture and inspected model metadata.
- Existing Windows `WeightManager` provides read-only section handles and bounded, zero-copy windowed regions. Each requested file range is aligned to the OS allocation granularity; only that view is mapped, and clones retain the view/section/file lifetime.
- Windows-only `ExpertWeightReader` now connects the manifest to `WeightManager`. Construction verifies the mapped model file size exactly matches the manifest's declared file size. `map_tensor(ExpertId, tensor_name)` resolves the exact registered range and maps only that tensor window; unknown experts/tensors and file-size mismatches fail closed. Returned `MappedExpertTensor` retains the mapped view through RAII.
- The reader maps one tensor per call rather than mapping an entire Expert's tensors eagerly. Callers should stage/consume and drop each view before requesting more ranges to keep view lifetime bounded.
- `ExpertDispatchCoordinator` accepts backend-provided layer-scoped Router selections, validates the complete route batch against the manifest, records distinct Expert observations atomically, and produces an opaque residency plan from `ExpertCachePlanner`.
- The dispatch plan distinguishes the current batch's `routed_experts` from `cache_resident_experts`. `map_routed_tensor` allows any Expert selected by the current Router batch to be read from the file-backed tier, even if its hot-cache observation threshold has not been reached. `map_cached_tensor` is separately gated by the cache residency plan. A cold active Expert must never become unavailable merely because it is not hot.
- `ExpertPrefetchScheduler` provides bounded item/byte queues, priority ordering, FIFO tie-breaking, queued/in-flight deduplication, cancellation, and RAII leases. It is a queue policy only; no worker threads are spawned and no model data is read by the scheduler.
- Windows-only `HostStagingBuffer` copies a mapped tensor into pageable Host RAM under a `ResourceBudget` lease. Its transfer-retention helper hands an `Arc` to `TransferCoordinator`, keeping the allocation and Host RAM reservation alive until the backend reports transfer completion. This is not pinned memory and does not submit CUDA DMA.

## Explicit non-claims

This is not yet a working Qwen4 Expert Offload engine. The following are not implemented:
- Qwen4-specific tensor-name-to-layer/expert mapping.
- Router output integration and expert prefetch prediction.
- Page-residency feedback and measured working-set/page-fault telemetry.
- Host expert execution, pinned staging allocation, CUDA DMA, kernels, and event-driven GPU cache eviction.
- Real hardware telemetry and measured latency/throughput.
- llama.cpp or native backend integration for this expert path.

The planner and manifest are metadata/control-plane foundations only. Source-level tests were authored but not run. No model file was inspected or loaded, no runtime was started, and no existing database or Knowledge artifact was changed.

## Storage boundary

Do not put Expert tensors in Set Database. Keep model tensors in a dedicated immutable Weight Store (initially the original GGUF/model files plus verified tensor-range manifests). Set Database remains a separate source of explicit knowledge and Experience. This separation preserves tensor layout, quantization, alignment, and backend execution requirements.

## Open design choice

The initial file-backed policy can use Windows demand-paged mmap as the canonical cold tier, with bounded pinned staging only for transfers. An explicit pageable Host RAM expert cache may be added if measurements show it improves reuse enough to justify duplicate memory. Keep this choice measurement-driven; do not duplicate mmap-backed pages preemptively.


## Windowed mapping implementation update

- Replaced whole-file `MapViewOfFile` with a read-only section handle plus per-region views.
- `WeightManager::region` validates the requested file range, aligns the underlying view offset to the allocation granularity returned by `GetSystemInfo`, and maps only the requested range plus its alignment prefix.
- `MappedRegion` exposes the exact requested byte slice, not the aligned prefix. Cloned regions share one RAII view; the view retains the section/file owner and is unmapped after the final clone drops.
- The file length is tracked as `u64`, so the entire model no longer needs to fit in one process-sized slice. Individual windows remain bounded by Rust's slice/address-space limits.
- This reduces the runtime's mapped virtual view to the ranges it actually requests. It does not guarantee those pages are resident in RAM, eliminate OS page faults, or provide page-residency telemetry.
- Source-level Windows tests cover unaligned ranges, exact byte exposure, bounds, zero-length rejection, read sharing, and lifetime. They were authored but not executed.


## Expert manifest to mapped tensor bridge

- Added Windows-only `runtime-core/src/expert_store.rs` with `ExpertWeightReader`, `MappedExpertTensor`, and `ExpertWeightStoreError`.
- `ExpertWeightReader::open` maps the read-only model file and rejects a manifest whose declared file size differs from the actual file length. `with_manager` allows callers to share an existing `WeightManager`.
- `map_tensor` resolves a layer-scoped `ExpertId` and exact tensor name from the verified manifest, then asks `WeightManager` to map only the registered absolute byte range. No tensor-name or byte-length inference is performed here.
- Each returned tensor view owns the underlying `MappedRegion`; clones share the same RAII view, and `release_file_mapping` removes the manager reference without invalidating outstanding tensor views.
- Mapping is deliberately one tensor per call. The caller controls staging cadence and should drop each view after consumption rather than materializing all tensors for an Expert at once.
- Added source-level Windows tests for exact tensor bytes, manifest/file-size mismatch, unknown tensor names, and unknown Expert IDs. These tests are authored but were not run.
- This connects manifest metadata to file-backed bytes only. It does not allocate Host/pinned buffers, invoke a Router, perform CUDA DMA, or integrate a model backend.


## Router-to-cache dispatch contract

- Added model-independent `runtime-core/src/expert_dispatch.rs` with `ExpertDispatchCoordinator`, opaque `ExpertDispatchPlan`, and snapshot/error types.
- Construction registers every Expert in the verified manifest with `ExpertCachePlanner`, using the descriptor's validated aggregate tensor byte count as its cache-cost estimate.
- Backend adapters submit a batch of layer-scoped `ExpertId` values through `observe_routes`. Duplicate IDs in one batch count once. The full batch is validated before mutation and observations are applied to a cloned planner, then published atomically; an unknown Expert or counter failure cannot partially update the hotness state.
- The resulting plan is an opaque coordinator-created value with separate active-route and cache-residency sets. `map_routed_tensor` permits current active Experts to be fetched from the file-backed tier even when cold; `map_cached_tensor` only permits Experts selected for cache residency.
- This is the seam where a future llama.cpp/native backend adapter can translate real Router outputs into canonical IDs. It does not parse logits, execute a Router, prefetch experts, allocate Host/pinned memory, or submit CUDA transfers.
- Added source-level tests for route hotness, duplicate route IDs, selected tensor mapping, capacity exclusion, and rejection of an unknown route without partial state mutation. Tests remain unexecuted.


## Active route versus cache residency correction

The dispatch contract explicitly separates execution availability from hot-cache promotion. Every valid Expert selected by the current Router batch must remain readable from the canonical file-backed weight store, regardless of the cache planner's observation threshold or VRAM capacity. The residency plan only decides which Experts are candidates for cache promotion; it must never gate whether an active route can execute. `ExpertDispatchPlan` therefore carries both the current batch's routed Expert IDs and the planner's cache-resident placements. `map_routed_tensor` uses the former, while `map_cached_tensor` uses the latter.


## Expert prefetch and Host staging

- Added platform-independent `runtime-core/src/expert_prefetch.rs` with a bounded priority queue. Both queued and in-flight work have independent item and byte limits.
- Queue order is priority descending and FIFO within a priority. Repeated queued Expert predictions are coalesced; a later higher-priority prediction upgrades the queued item without increasing its byte reservation. In-flight Experts are deduplicated as well.
- `take_next` yields an RAII `PrefetchLease`. Dropping/cancelling an unsubmitted lease releases in-flight accounting. A backend worker must retain the lease while it owns work and complete it only after its own operation finishes. The scheduler does not create threads or perform IO.
- A large high-priority request that cannot fit the current in-flight byte budget does not block smaller requests that can fit. Queue heap storage is compacted on priority upgrades and cancellation so stale nodes cannot grow without bound.
- Added Windows-only `runtime-core/src/host_staging.rs` with `HostStagingBuffer`. It allocates pageable `Vec<u8>` storage only after reserving the shared Host RAM budget, supports copying a mapped Expert tensor, and releases the reservation with the final owner.
- `HostStagingBuffer::retain_for_host_to_device` hands an `Arc<HostStagingBuffer>` to `TransferCoordinator`. The transfer lease therefore retains the actual staging allocation and its budget lease until completion is reported. This method reserves lifetime/accounting only; it does not pin pages or submit a CUDA transfer.
- The backend-neutral pinned-memory ownership contract now exists, but a concrete backend allocator, unregister/free implementation, and measured pinning policy remain unimplemented. Ordinary pageable staging is not mislabeled as pinned memory.
- Source-level tests cover queue bounds, priority/FIFO, queued and in-flight deduplication, head-of-line avoidance, lease cleanup, Host RAM quotas, and transfer-retained staging. Tests are authored but not run.


## Pinned Host allocation boundary

The runtime now defines `PinnedHostMemoryProvider`, `PinnedHostAllocation`, and `PinnedHostBuffer` as backend-neutral ownership contracts. The provider is responsible for using a real backend-supported page-locked allocation or registration API and for unregistering/freeing it when the allocation drops. Do not implement this by relabeling pageable Vec storage or Windows `VirtualLock` as CUDA-pinned memory.

Pinned allocations reserve `BudgetKind::PinnedHostRam`, which atomically charges both total Host RAM and pinned Host RAM. Reservation occurs before provider allocation; failures release the reservation through RAII. The pinned allocation and budget remain alive while Arc owners exist. The generic `retain_for_host_to_device` helper places an Arc into `TransferCoordinator` for adapter-managed retention. The context-aware `submit_host_to_device` path owns the submission transition itself, retains both source and destination/context, and completes the lease only after its event confirms the DMA no longer accesses either endpoint.

This is an interface and lifetime/accounting slice, not a CUDA implementation. No concrete CUDA allocator, host registration, stream submission, event polling/wait, cancellation/drain, or Device-to-Host staging has been implemented. The fake provider tests ownership semantics only and does not prove physical page locking.


## CUDA H2D adapter contract

Added a CUDA-facing contract without adding a CUDA dependency. `CudaContextOwner` and `CudaContext` retain the native context; `CudaDeviceAllocationOwner` and `CudaDeviceBuffer` bind one allocation to that context. `CudaTransferAdapter` receives the pinned source pointer and a borrowed context-bound destination, then returns an opaque completion event. The adapter's stable context identity must match the destination context, and the requested byte count must fit both endpoints.

`TrackedCudaTransfer` couples the event with a `TransferLease` whose coordinator record retains a composite owner for the pinned source and destination/context. `poll_complete` and `wait_complete` release that composite only after the adapter confirms completion. Dropping a tracked transfer while it is still in flight detaches the record; the process-level `TransferCoordinator` and event-reconciliation owner must remain alive until completion is reconciled.

Submission ownership is marked before calling the adapter, so there is no fallible host bookkeeping transition after DMA may have been queued. An adapter must guarantee that a submission error means no transfer was enqueued; uncertain submission state must be drained/reconciled before returning an error.

The interface does not implement CUDA. A concrete adapter still needs native context creation/destruction, device allocation/free, stream selection, async copy submission, event query/wait, error/drain handling, and D2H support.

The process-level `PinnedHostMemoryManager` now owns the shared `ResourceBudget` and provider, while each allocation remains an independently reference-counted buffer so asynchronous transfer ownership can outlive its originating request.

## CUDA context, transfer, and shutdown lifecycle

- Added a backend-owned `CudaContextOwner` contract and reference-counted `CudaContext`. A `CudaDeviceBuffer` binds one allocation to one context identity and rejects a mismatched allocation/context pair.
- The device-buffer owner holds the allocation before the context field, so Rust drops the allocation owner first and the context owner afterward. Backend allocation owners must still ensure their native free operation is valid under that retained context.
- H2D submission validates that the adapter and destination use the same context and that the destination is large enough.
- `TransferCoordinator` now retains a composite containing the adapter/event-stream owner, pinned source, and destination device allocation/context. Neither endpoint nor adapter-owned event resources can be released until completion is reconciled, including when the caller drops its `TrackedCudaTransfer`.
- Submission is marked in the coordinator before calling the adapter, eliminating a fallible ownership transition after DMA may have been queued. Adapter submission errors must guarantee that no DMA was enqueued; uncertain submission state must be drained/reconciled before returning.
- Fake-adapter source tests cover context mismatch rejection, source/destination/context retention through event completion, cleanup when submission is rejected before enqueue, and adapter retention after the tracked handle is dropped. `TrackedCudaTransfer` polls/waits through the exact adapter instance that created its event. Tests remain unexecuted. No concrete CUDA runtime, stream, event, allocator, device reset, or kernel path has been implemented.

### Ordered CUDA shutdown barrier

The runtime now has an explicit shutdown contract spanning transfer admission, device allocations, backend work, and native context synchronization. Each independently managed CUDA context must use its own `TransferCoordinator` and one live transfer-adapter instance; sharing a coordinator or swapping adapters while the context is live would couple or bypass independent shutdown domains.

1. `TransferCoordinator::begin_shutdown` atomically closes new transfer admission. A lease that was reserved but not yet promoted to submitted is rejected by `mark_submitted` and releases its unsubmitted reservation.
2. `CudaContext::begin_shutdown` closes new `CudaDeviceBuffer` allocation admission. Each accepted device buffer registers a live allocation; its registration is released only after the native allocation owner drops.
3. `CudaTransferAdapter::begin_shutdown` stops new backend work and serializes with in-progress submissions. It must be idempotent because shutdown can be retried after a partial backend failure.
4. `CudaShutdownCoordinator::finish` enumerates retained CUDA transfer resources and waits each event through the exact adapter that created it, including detached transfers whose request-side handle was dropped. It then waits for any remaining non-CUDA transfer records to be reconciled by their own completion watchers. `TransferCoordinator::wait_until_drained` never treats timeout as permission to free memory. Submitted records hold a self-keepalive on coordinator state; losing the last external owner therefore leaks unresolved resources safely instead of freeing memory that DMA may still access. A completion owner must retain a coordinator clone to reconcile the record.
5. `CudaContext::wait_for_allocations` waits until every registered device allocation has dropped.
6. Only after transfer and allocation drain does `CudaTransferAdapter::synchronize` synchronize the native context. A successful `CudaShutdownReport` means the caller can drop all remaining context/adapter owners; native context destruction occurs when the final backend owner is dropped.

`CudaShutdownCoordinator::finish` is retryable after timeout. CUDA events are drained by the coordinator itself; non-CUDA transfer backends still require their own live reconciliation owners. This is lifecycle orchestration and fake-adapter coverage only, not a concrete CUDA runtime implementation.
