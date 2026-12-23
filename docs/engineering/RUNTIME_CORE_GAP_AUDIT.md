# Runtime Core Implementation and Gap Audit

Updated: 2026-12-22  
Branch: `crazy-ai/runtime-core`

## Executive status

Runtime Core has a substantial backend-neutral control-plane and ownership-policy foundation. It is not yet the active CRAI inference engine. The presence of a policy, lease, or adapter trait must not be interpreted as proof that the corresponding CUDA/llama.cpp resource is physically allocated or used.

## Module status

| Area | Implemented | Remaining acceptance boundary |
|---|---|---|
| KV Cache Ownership | Reference-counted block ownership, unique sequence IDs, model-scoped prefix LRU, allocator-backed CUDA pool bridge, per-block offsets, RuntimeCore unload guards, llama.cpp server slot ownership and prompt-cache reuse | HTTP path delegates physical K/V allocation to llama.cpp; no production Rust CUDA provider or native per-block tensor binding yet; physical occupied-byte value is occupancy-derived estimate |
| Pinned Memory / Transfer | Provider contract, budget accounting, pinned buffer ownership, transfer leases, detached submitted-resource retention, completion and shutdown coordination | No production CUDA provider/event adapter wired to the active inference backend; current tests use fake providers/adapters |
| Conversation Slots | Bounded slots, LRU selection, interactive keep-alive protection, active lease safety, RuntimeCore submit_with_session binding, dispatch-time lease acquisition, lossless backpressure/requeue, model-scoped llama.cpp slot ownership and idle eviction | Stable CRAI conversation ID is not yet pinned to a fixed llama.cpp slot; local cached-token accounting remains a hint rather than backend KV identity |
| Runtime Telemetry | Request EWMA, TTFT/prefill/decode rates, backend RAM/VRAM/KV gauges, transfer/expert counters, failed/cancelled request counters | Real memory and KV values depend on a concrete backend reporting observed values; no native allocator/process sampling integration in Runtime Core itself |
| Working Set | Request-scoped RAM buffers, bounded spill, streaming copy, cleanup accounting, spill quota and orphan accounting; RequestContext integration | No crash-recovery scavenger for stale spill files; Windows ACL hardening of spill directory is explicitly outside this module |
| RuntimeCore Orchestrator | Model lifecycle, admission queue, cancellation, model-aware backend dispatch, unload guard, context integration, telemetry, transfer snapshot, model-scoped KV pool ownership, dispatch-time conversation slots, planner-backed same-model batch dispatch | Backend batch dispatch is concurrent; iteration-level prefill/decode execution is owned by the llama.cpp server scheduler rather than manually stepped by RuntimeCore |
| Scheduler | Bounded queue, priorities, aging, FIFO tie-break, cancellation, same-model batch selection and deferred requeue | RuntimeCore plans queued prefill admission; decode iteration scheduling remains inside the inference engine |
| Weight / Expert Placement | GGUF parser, tensor inventory, Windows file mapping, placement/cache/prefetch policy, staging and transfer ownership | No production model-family router adapter feeding actual expert route IDs and no complete CPU/GPU overlap execution path |
| Verification | Claim/evidence state machine and bounded retry policy | Model calls and retrieval are intentionally external; not a runtime inference engine feature |

## Changes in this pass

- Added backend-owned KV backing allocation contracts with checked total byte calculations and exact size validation.
- Added active KV sequence accounting, including zero-token leases, so model unload cannot race a live sequence owner.
- Integrated model-scoped KV pool registration and allocation into RuntimeCore; unload refuses while sequence leases are active and removes a pool only after successful backend unload.
- Added separate successful, failed, and cancelled request telemetry and connected backend generation errors to failure accounting.
- Bound explicit session IDs to RuntimeCore generation requests, acquired slots only at dispatch, and preserved queued requests/tickets when protected slots are unavailable.
- Added regression tests for backing ownership, mismatch rejection, KV unload coordination, zero-token leases, and backend failure accounting.

## Latest integration progress (2026-12-22)

- Added model-aware backend dispatch methods, including context-backed dispatch, while retaining default compatibility for existing single-model adapters.
- RuntimeCore passes the selected model ID to backend execution. This closes the prior ambiguity where a shared adapter could only infer a single globally loaded model.
- LlamaCppHttpAdapter now tracks multiple loaded model IDs, verifies externally loaded model adoption, and supports per-model endpoint bindings so a RuntimeManager-selected primary/failover endpoint can be pinned to a model identity.
- RuntimeCore and ModelLifecycle now support verified adoption of a model already loaded by an external lifecycle owner, avoiding a duplicate load request. Adoption tests assert that the backend load method is not called.
- The Backend Chat path is now routed through RuntimeCore. RuntimeManager remains the owner of primary/failover selection, distributed admission, and resource-pressure policy; RuntimeCore receives the selected model identity and holds the admission lease for the request lifetime.

## Chat integration through RuntimeCore (2026-12-22)

- Replaced the Axum `/api/chat` direct llama.cpp HTTP dispatch with a shared RuntimeCore and `LlamaCppHttpAdapter` execution path.
- RuntimeManager remains authoritative for primary/failover selection and distributed admission. The selected model ID and leased endpoint are bound to the adapter before model adoption/dispatch, and the RuntimeLease remains alive until the non-streaming request completes or the streaming response is consumed/dropped.
- Added request-specific `RuntimeCore::run_ticket` and scheduler dequeue so concurrent Chat handlers execute only their own submitted ticket rather than racing through a shared `run_next` queue.
- Structured messages preserve their original JSON object, including tool-call metadata and non-string content fields. Additional OpenAI-compatible generation options are serialized separately and merged by the HTTP adapter without overriding RuntimeCore-owned model/messages/token/temperature/stream fields.
- Streaming output is bridged from RuntimeCore TokenSink events to OpenAI-compatible SSE chunks. Dropping the response invokes RuntimeCore cancellation, which cooperatively cancels the upstream llama.cpp stream. Non-streaming requests aggregate the same token events into the existing Chat response shape.
- Updated Full Chat HTTP E2E mock runtime to expose model residency and SSE generation endpoints, and added request-ticket isolation tests.
- Implementation and regression tests are committed. The user confirmed the item-1 CI run succeeded; this section records the implemented path, while item-2 KV changes are validated separately.

## Batch Execution integration (2026-12-22)

- Added backend batch contracts: `BatchGenerationRequest`, `BatchGenerationResult`, and request-scoped `BatchTokenSink`. Each request carries its own cancellation flag, model identity, optional bounded context, phase, and planner token budget. Backends without batch support retain a serial compatibility fallback.
- Added `RuntimeCore::run_batch`: selects same-model work through RequestScheduler priority/aging, plans bounded prefill chunks and active sequence limits through BatchPlanner, requeues deferred/other-model work with original ticket age, and maintains per-request in-flight guards and cancellation.
- RuntimeCore now records each in-flight request's phase. The first backend token transitions that request from Prefill to Decode; subsequent batch admissions include active Decode sequences as planner candidates, reserving decode capacity while admitting bounded new Prefill work. The actual token-by-token decode iteration remains owned by llama.cpp's server scheduler.
- Added concurrent `LlamaCppHttpAdapter::generate_batch` using concurrent HTTP futures. Token events are routed by request ID, not by shared positional ordering. llama.cpp's internal server scheduler performs actual iteration-level prefill/decode scheduling and dynamic token-batch assembly; RuntimeCore does not claim to manually control native tensor decode steps over the HTTP API.
- Routed the Backend Chat path through shared batch workers. A short coalescing window gathers concurrently admitted Chat requests, a request-ID channel registry routes each stream independently, and the RuntimeCore in-flight cap bounds concurrent batches. Cancellation removes queued tickets or flips only the owning request's cancellation flag.
- Added RuntimeCore tests for planner-backed dispatch, bounded prefill budgets, request-scoped events, and cancelling one in-flight batch member without cancelling its neighbour.
- Added adapter integration coverage that checks overlapping HTTP requests against a mock server, independent cancellation of a pre-cancelled member, and per-request event routing.

## Actual llama.cpp KV integration (2026-12-22)

- The physical K/V tensor allocator remains llama.cpp/ggml-owned. With the pinned CUDA build, llama.cpp allocates K/V backend buffers when its model context is created and releases them with context/model teardown. CRAI deliberately does not allocate a second unrelated CUDA buffer and label it as the model KV cache.
- Added a reproducible Windows CUDA build entry point, `scripts/Build-CraiLlamaCpp.ps1`. It checks out the exact commit in `third_party/llama.cpp.lock.json`, applies the pinned CRAI patch series, and builds `llama-server` with `GGML_CUDA=ON`. Added read-only live verification through `scripts/Test-CraiKvRuntime.ps1`.
- Added physical KV allocator observations to the llama.cpp `/props` adapter path. The CRAI patch exports allocated capacity, occupancy-derived byte estimate, occupied/total cells, and K/V types from the live llama context. RuntimeCore stores the observed capacity, occupancy-derived byte estimate, cell occupancy, and sequence gauges without overwriting unrelated memory gauges.
- Chat requests explicitly set `cache_prompt=true`, delegating actual token-prefix matching/reuse and KV cell management to llama.cpp's server slot scheduler.
- Added `/slots` observation support. Slot IDs, processing state, context capacity, prompt tokens, cached prompt tokens, and generated tokens are read from llama.cpp rather than estimated by RuntimeCore. A pinned llama.cpp patch returns `id_slot` in OpenAI chat SSE events, and the adapter keeps a bounded request-ID-to-slot ownership map. Backend-neutral KV snapshot and idle-eviction contracts now expose this through RuntimeCore.
- Added guarded idle-slot eviction. CRAI refuses to erase a slot reported as processing. Patch 0005 removes the unnecessary save-path requirement for the erase action while retaining the save/restore requirement.
- Added a bounded model-scoped RuntimeCore prefix-lease cache with LRU eviction, unique lease IDs, cross-model pool validation, and unload cleanup. It retains/relinquishes block ownership and active forks safely. This is ownership metadata only; physical token-prefix reuse is performed by llama.cpp, not by this Rust metadata cache.
- Added tests for physical telemetry parsing, invalid allocator counters, slot parsing, active-slot rejection boundary (parser-level), prefix lease sharing, LRU eviction, and cache counters.

### RuntimeCore KV allocator and lifecycle integration (2026-12-22)

- Added a `CudaDeviceMemoryProvider` contract. A concrete backend provider allocates a device buffer in its live CUDA context and returns a `CudaDeviceAllocationOwner` whose Drop releases the native allocation. `CudaKvBackingAllocator` adapts that provider to `KvBackingAllocator` and retains the `CudaDeviceBuffer` until the last pool/sequence lease is dropped.
- Added opaque device handle/context reporting and checked byte offsets for each KV block. RuntimeCore does not interpret the handle or invent a CUDA runtime; the backend that owns the context is responsible for binding block offsets to its tensor layout.
- Added `InferenceBackend::kv_backing_allocator` and `RuntimeCore::register_backend_kv_cache_pool`. A backend without an externally addressable allocator fails explicitly instead of silently creating a metadata-only pool. The current HTTP adapter intentionally does not expose a raw allocator because llama.cpp owns its internal K/V tensors.
- RuntimeCore now owns model-scoped `KvPrefixCache` instances, exposes insert/acquire/snapshot operations, and clears idle cache-held leases during model unload. Active forks continue to block unload. Sequence IDs are unique while leases are live, and cross-model pool leases are rejected.
- LlamaCppHttpAdapter scopes request-to-slot ownership by both model ID and slot ID, removes ownership after slot eviction/model unload, and probes the instrumented `/props` endpoint when a model is loaded/adopted. The adapter advertises physical KV telemetry only for models where the endpoint was discovered.
- RuntimeCore refreshes physical KV observations after explicit sequence eviction. The backend telemetry is sampled after successful generation while the model remains protected by its in-flight guard.
- Extended `scripts/Test-CraiKvRuntime.ps1` with opt-in live lifecycle checks: `-ExerciseSequence -Model <id>` generates a prompt, verifies the actual returned slot and occupied cells, erases the idle slot, and verifies occupied cells decrease while the context's backing capacity remains allocated. `-UnloadModel -Model <id>` verifies the server transitions the model to unloaded/sleeping and that the KV backing capacity is no longer reported. These options mutate the target server and should be used only on an isolated test instance.
### Remaining acceptance boundaries for KV

- The pinned CUDA llama.cpp build has not yet been executed on the target Windows/CUDA machine in this pass. Run `scripts/Build-CraiLlamaCpp.ps1`, launch the resulting server with `--slots`, and then run `scripts/Test-CraiKvRuntime.ps1 -BaseUrl <server-url>` before claiming live physical allocation verification.
- The server must expose `/slots` (start with `--slots`) for sequence/slot gauges and explicit idle-slot eviction. When unavailable, CRAI leaves sequence gauges unchanged rather than reporting fabricated zeroes.
- CUDA allocation/free is performed by llama.cpp's ggml CUDA backend and context lifecycle. CRAI does not allocate duplicate K/V tensors through Rust. Individual K/V tensor pointers are intentionally not exported by the HTTP server; direct per-block tensor pointer management remains a native-backend-only boundary, not required for the HTTP-backed cache path.
- Prefix matching and automatic slot eviction are llama.cpp-managed. CRAI can inspect slots and explicitly erase idle ones. Request IDs are mapped to the actual backend slot ID, but a stable CRAI conversation ID is not yet pinned to a fixed slot.

## Required remaining implementation

### 1. Concrete inference adapter
- The llama.cpp HTTP adapter foundation is implemented and now supports explicit model-aware dispatch for multiple loaded model IDs.
- Load/unload are status-confirmed through `/models`; generation uses the model ID selected by RuntimeCore rather than mutable single-model global state.
- Implemented OpenAI-compatible SSE streaming, bounded 1 MiB event-line buffering, observed first-content timing, usage extraction when provided, and cooperative cancellation by dropping the upstream response stream. The adapter advertises streaming/cancellation; native KV telemetry and sequence ownership are available only with the pinned CRAI-instrumented llama.cpp server. Batch execution remains unclaimed.

### 2. Real KV execution
- For the HTTP-backed llama.cpp path, use the engine-owned ggml allocator and backend slot ownership rather than a second Rust allocation. Direct tensor-address APIs and append/read operations are reserved for the Native Adapter path.
- Prefix reuse and slot eviction are backend-confirmed through llama.cpp's prompt cache and slot scheduler. The Rust prefix-lease cache remains metadata policy only.
- Reconcile KV allocation lifetime with model unload, backend context reset, cancellation, and transfer completion.

### 3. Request/session integration
- Connect the existing submit_with_session identity to the frontend/API request contract and ensure session identity is authenticated/authorized by the Backend.
- Replace token-count estimates with backend-confirmed reusable KV state and actual prefix identity.
- Bind slot eviction to actual backend KV eviction/release.

### 4. Transfer and memory integration
- Implement concrete pinned-host and CUDA transfer providers for the selected backend.
- Tie event completion to TransferCoordinator completion; drain all submitted resources before context/device teardown.
- Report actual RAM, pinned RAM, VRAM, and KV allocation observations rather than estimates.

### 5. Execution scheduling
- Validate the new backend batch API and concurrent llama.cpp HTTP dispatch against a real server, including per-request cancellation and stream routing.
- Exercise BatchPlanner prefill chunking, sequence limits, and fairness under mixed queue pressure; llama.cpp owns actual prefill/decode iteration scheduling.
- Keep the serial compatibility fallback for backends that cannot safely batch.

### 6. Integration and acceptance
- RuntimeCore is now wired into the CRAI Backend Chat path while retaining RuntimeManager failover, distributed admission, and selected model identity.
- Validate the updated mock Full Chat HTTP E2E and add a real llama.cpp process/disposable-model E2E before production acceptance.
- Run concurrency, cancellation, model unload, memory pressure, prefix reuse, failover continuity, and long-duration soak tests on the target Windows machine.
- Record model hash, backend build, driver, GPU, context, quantization, workload, output parity, and observed memory in each benchmark.

## Completion rule

Runtime Core is production-integrated only when the concrete adapter, backend integration, real KV/transfer ownership, request/session binding, and Windows acceptance evidence all pass. Unit tests of policy modules alone do not close those gates.


## GPU Telemetry integration (2026-12-23)

- Added a bounded two-second `nvidia-smi` sampler for every visible NVIDIA device. The runtime status response reports aggregate total/used/free VRAM, GPU count, and minimum per-device free VRAM; the minimum remains the conservative value used by RuntimeManager admission budgeting.
- RuntimeCore telemetry now stores GPU total/used/free bytes and model-weight bytes independently from KV gauges. GPU samples cannot overwrite KV occupancy or active-sequence observations.
- The Backend runtime status endpoint now refreshes the RuntimeCore telemetry snapshot and exposes `gpu_memory`, `model_memory`, `kv_cache`, and `runtime_core_telemetry`.
- Model-weight bytes are summed from llama.cpp `GET /models` `memory.effective.devices[].model` entries whose `kind` is `device`. The documented `min`/`max`/`effective` device measurements are byte sizes; host model memory remains distinguishable in the raw payload. Unloaded models without an `effective` measurement report model-weight bytes as unavailable.
- Physical KV capacity/occupied-byte estimate/cell occupancy come from the CRAI-patched llama.cpp `/props`; active and resident sequence counts and per-slot prompt/decode observations come from `/slots`. Unsupported endpoints remain unavailable rather than producing fabricated zeroes.
- Streaming Chat requests now ask for the final usage event using `stream_options.include_usage`. RuntimeCore's existing request observations expose TTFT, prefill throughput, and decode token throughput as EWMA metrics.
- Added deterministic tests for multi-GPU CSV aggregation, invalid GPU samples, explicit model-weight byte extraction, isolated GPU/KV gauge updates, and adapter KV sequence snapshots/usage request payload.
- Live telemetry still depends on the deployed llama.cpp build exposing the CRAI native telemetry patch and `--slots`; model-weight byte normalization is intentionally unavailable when the server does not provide explicit byte units.
