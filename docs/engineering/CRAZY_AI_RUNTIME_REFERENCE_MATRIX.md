# CRazy AI Runtime: Reference Architecture and Adoption Matrix

Date: 2026-12-18  
Target: Windows 11 x64, Rust-first, Ryzen 9 7950X3D, RTX 4070 SUPER 12 GB, 64 GB RAM

## Executive decision

CRazy AI should learn from complete inference systems, not become a thin wrapper around one of them. It will own the control plane, memory and weight placement policy, scheduling, model lifecycle, KV ownership, telemetry normalization, and eventually its own Windows-native execution path.

The first execution path remains llama.cpp because the current workload is GGUF-based and Windows-native. Strata is now the primary specialized reference for large MoE models on consumer hardware. Strata is not a generic drop-in runtime: its documented engine is a specialized C++ implementation with CUDA/HIP/SYCL/Metal paths and ggml-derived components, focused on particular model families.

No upstream source code has been copied. This review extracts architecture and algorithms. Any future source reuse requires separate license, provenance, security, and maintenance review.

## Strata: Niko1221/Strata

Repository: https://github.com/Niko1221/Strata

Reviewed public documentation and repository structure on 2026-12-18:
- README.md, AGENTS.md, docs/HOW_IT_WORKS.md, docs/DETAILS.md, docs/MODELS.md.
- Engine source areas: core, qwen35, prefill, spec, mgpu, split, ngram, platform, and kernels.

### Strata's documented execution shape (model-specific)

For the documented Qwen3.8-Flash-Next path, Strata describes 24,576 routed experts with a small active subset per token. It keeps the full expert set in host RAM, keeps hot experts in VRAM, and lets CPU workers compute non-resident experts while the GPU continues dense/shared work. It also documents an SSD-resident n-gram lookup table, model-native MTP drafting, prompt lookup, chunked prefill up to 8,192 tokens, and long-context KV streaming/quantization. These are Strata's model-specific choices, not universal constants for every MoE architecture.

Strata's batching notes add a useful session policy: keep recently used, sufficiently large interactive chats in slots for a keep-alive window; route side requests to an empty or least-recently-used slot. Each additional slot costs memory. Batched MTP is separately capability-gated and can be disabled by some pipelined multi-GPU topologies. Its KV-prefetch notes require a copy-stream completion/release event before staging buffers are reused, including on early return and teardown. The disjoint-cache notes query peer ownership live so a helper GPU and primary GPU do not cache the same expert.

Strata is MIT-licensed. CRazy AI has adopted design patterns, not copied source. Any future code reuse must retain required notices and be reviewed for the licenses of Strata's bundled third-party components and model files.

### Valuable design patterns

1. **Heterogeneous MoE execution.** Keep experts in host memory where possible, cache frequently routed experts in VRAM, and compute non-resident experts on CPU while GPU work continues.
2. **Adaptive expert residency.** Select a bounded hot-expert set from routing observations. A production policy must consider expert byte size, route frequency, transfer cost, cache churn, and memory headroom, not frequency alone.
3. **CPU/GPU overlap.** Pipeline transfers and CPU expert work against GPU attention/compute with explicit completion dependencies. Measure whether PCIe, CPU memory bandwidth, or GPU kernels are the bottleneck.
4. **Long-context KV.** Quantized KV, host/device tiers, streaming, bounded windows, and residency-aware prefetch are valuable directions. Preserve attention semantics and compare against a reference implementation.
5. **Model-native speculative decoding.** MTP/draft-verify and prompt/suffix lookup can reduce serial decode steps. Gate them by exact architecture and draft-weight support; measure acceptance rate and output parity.
6. **Chunked prefill.** Process long prompts in bounded chunks so prefill yields to decode work.
7. **Conversation slot retention.** Keep multiple conversation slots so short side requests do not evict the main chat and force full prompt reprocessing. Reuse the slot for a continuing session and evict only idle, eligible slots using an explicit LRU/keep-alive policy.
8. **Safe asynchronous KV prefetch.** Overlap host-to-device KV transfers with compute only when stream/event dependencies protect staging-buffer ownership. Drain pending copies on early returns, cancellation, relayout, and destruction.
9. **Disjoint multi-GPU expert residency.** Prevent helper and primary GPU caches from promoting the same expert. Query live peer ownership rather than relying on a stale mask copied at model load.
10. **Memory-pressure modes.** Treat full host residency, hybrid host/device residency, and file-backed low-RAM fallback as distinct plans. Never label file-backed weights as resident RAM.
11. **Hardware-specific dispatch.** Keep CPU ISA, GPU architecture, driver, backend, and model capability checks explicit.
12. **Parity-first kernels.** Strata's engine tree contains extensive kernel parity tests and microbenchmarks. CRazy AI must require correctness fixtures before accepting optimized kernels.

### Boundaries and cautions

- Strata's public measurements describe specific models, quantizations, builds, and hardware. They are not performance predictions for arbitrary GGUFs or CRazy AI.
- The documented Qwen3.8 Flash-Next expert layout is not a universal MoE layout. Model metadata must drive execution planning.
- CPU/GPU overlap can regress performance when it saturates memory bandwidth or PCIe.
- Pinning all host experts is unsafe without strict budgets and OS headroom on a 64 GB machine already running Windows and other services.
- Expert-cache frequency alone is insufficient. Cache admission needs byte-aware scoring, transfer cost, and churn controls.
- MTP requires the correct draft head/weights and exact architecture support. A model family label is not proof. Batched MTP can require per-slot draft state and VRAM; some pipelined multi-GPU layouts disable it or select a different scheduling mode.
- Parallel conversation slots consume memory and can change throughput. Strata's default is one slot; more slots are workload- and backend-dependent.
- Asynchronous KV prefetch is not free: it needs explicit event ordering and buffer-lifetime protection, and the published example is opt-in because short contexts may not benefit.
- A disjoint expert cache must coordinate ownership across devices. A local hot-set planner without peer-cache information can duplicate weights and waste VRAM.
- Strata's custom quantization packs are not interchangeable with arbitrary GGUF quantizations.
- A Rust policy layer does not reproduce native kernels, CUDA memory management, or asynchronous DMA.

## Adoption matrix

| Reference | Valuable design | CRazy AI adoption | Boundary |
|---|---|---|---|
| Strata | MoE host/GPU split, expert cache, CPU/GPU overlap, MTP, long-context KV, chunked prefill, conversation slots, disjoint peer caches, parity tests | Expert residency policy, heterogeneous placement, transfer/compute coordinator, slot retention, safe prefetch contracts, peer-aware cache planning, capability manifest, parity harness | Specialized engine; no blind kernel or quantization copy |
| llama.cpp | GGUF, mmap, quantized kernels, CPU/GPU placement, server API | First execution adapter and compatibility baseline | Do not reimplement mature kernels before profiling |
| vLLM | PagedAttention, continuous batching, chunked prefill, prefix caching | Paged KV ownership, iteration batch planner, later backend-backed KV allocation | Python/PyTorch/CUDA serving stack is not a Windows-native Rust dependency |
| SGLang | RadixAttention and prefix reuse for agentic patterns | Prefix identity, immutable prefix graph, copy-on-write contract | Metadata alone cannot share backend KV tensors |
| TensorRT-LLM | In-flight batching, KV pools, cross-request reuse, eviction | KV block policy and eviction decisions | NVIDIA-specific engine and build constraints |
| ExLlamaV3 | Consumer GPU quantization, CPU offload, dynamic batching, speculative decoding | Benchmark candidate for compatible model formats | EXL3 is not interchangeable with GGUF |
| KTransformers | Heterogeneous CPU/GPU execution and MoE placement | Expert residency and transfer accounting | Research kernels are not a drop-in Windows/Rust runtime |

## Target architecture

~~~text
Request / Agent
     |
Admission + Backpressure
     |
Priority Scheduler ---- Model Lifecycle
     |                         |
Iteration Batch Planner    Model Capability Manifest
     |                         |
Prefill / Decode Planner   GGUF Metadata + Tensor Inventory
     |                         |
KV Policy <------------> Weight / Residency Manager
     |                         |
Prefix Cache              Host RAM / VRAM / File-backed tiers
     |                         |
Execution Adapter <---- Transfer + CPU/GPU Work Coordinator
     |
llama.cpp first, native kernels only after measured need
     |
Normalized Telemetry + Quality / Parity Harness
~~~

## Required engineering layers

### Control plane
- Model registry, generation-safe lifecycle, backend capability negotiation.
- Bounded admission, cancellation, priority aging, per-class fairness.
- Separate queued, admitted, running, cancelling, and completed states.
- Unload waits for request, KV lease, and weight mapping ownership to drain.

### Weight and memory plane
- Bounded GGUF metadata parser and tensor inventory with checked offsets.
- File-backed mappings with explicit lifetime; never copy a whole model into a temporary Vec.
- Host RAM, pinned host RAM, VRAM, and file-backed residency tracked separately.
- A deterministic multi-tier placement planner respects OS/runtime reserves and charges pinned RAM against total host RAM.
- Windows read-only mappings own their file/section/view lifetimes; mapped regions retain the mapping until the last owner releases it.
- Asynchronous transfer staging leases retain their backing resource until a completion event is confirmed; dropping a submitted lease must not free the staging buffer.
- Pinned host reservations consume both the pinned-memory sub-budget and total host RAM budget.
- Reservations are budgets, not proof of physical allocation.
- Expert placement considers route frequency, bytes, transfer latency, and headroom. Peer-resident IDs are refreshed for each promotion plan, not cached once at model load.
- Prefetch is bounded, cancellable, and demand-aware.
- Peer GPU expert ownership is consulted live to avoid duplicate cache residency.
- Async transfer staging buffers are not reused until their completion events have fired; cancellation and teardown drain outstanding work.
- A submitted transfer whose caller is dropped remains accounted as detached in-flight work until the event watcher explicitly completes it.

### Execution plane
- Separate prefill and decode queues. Chunked prefill yields to decode under pressure.
- Conversation slots preserve session state; side requests must not evict a recently active main chat unnecessarily. The initial policy protects only interactive sessions with at least 2,048 cached tokens during a 10-minute keep-alive window; both thresholds are configurable.
- Reserve bounded prefill capacity while decode streams are active so decode-first policy cannot starve new prompts indefinitely.
- Continuous batching only when the backend exposes safe dynamic batch operations.
- Batched MTP is negotiated per model/backend and per batch topology using a distinct capability flag; never assume it composes with every multi-GPU pipeline.
- CPU/GPU overlap uses explicit completion events and bounded in-flight buffers.
- MTP and prompt lookup are opt-in per model/backend capability.
- Kernel specialization is capability-gated and parity-tested.

### KV and conversation plane
- Paged block ownership, sequence leases, prefix sharing, copy-on-write, and bounded eviction.
- KV quantization is model/backend-specific and validated for quality regression.
- Host spill and streaming are explicit states with measured transfer costs.
- Conversation persistence and execution-prefix reuse are separate concepts.

### Observability
- TTFT, prefill tok/s, decode tok/s, inter-token latency, queue wait, batch occupancy.
- Normalize backend observations into EWMA latency/rate metrics, live RAM/VRAM/KV gauges, transfer counters, and expert-cache hit/miss counters.
- Host committed/working-set/pinned bytes, VRAM used/free, KV bytes by tier, expert hit/miss and transfer bytes.
- CPU utilization by worker pool, GPU utilization, PCIe throughput, page faults, SSD read latency.
- Every optimization records baseline, workload, hardware, output parity, and regressions.
- Never publish benchmark claims from estimates or synthetic-only tests.

## Implementation order

1. Repair and complete runtime-core contracts. The last Windows CI run exposed missing scheduler declarations and methods attached to the wrong impl.
2. Integrate scheduler, lifecycle, budgets, KV ownership, conversation slots, and execution adapter into RuntimeCore.
3. Complete GGUF metadata parsing and tensor inventory with adversarial-input limits.
4. Add Windows file mapping and observed residency telemetry.
5. Add byte-aware, peer-aware expert-cache and host/VRAM placement policies.
6. Add prefill/decode iteration planning, session-slot admission, and backpressure.
7. Add llama.cpp adapter parity for lifecycle, generation, streaming, cancellation, and actual memory telemetry.
8. Add backend-confirmed KV allocation, prefix reuse, eviction, and spill.
9. Add model-gated MTP/speculative decoding.
10. Prototype CPU/GPU overlap and custom CUDA kernels only after profiling.
11. Build native execution only when measured end-to-end gains justify its maintenance cost.

## Primary references

- GGML tensor type registry baseline: https://github.com/ggml-org/llama.cpp/tree/f76d439510885e6a3eff9a8cb58a05a58db589c4/ggml
- Strata: https://github.com/Niko1221/Strata
- Strata architecture: https://github.com/Niko1221/Strata/blob/main/docs/HOW_IT_WORKS.md
- Strata engine details: https://github.com/Niko1221/Strata/blob/main/docs/DETAILS.md
- Strata batching: https://github.com/Niko1221/Strata/blob/main/docs/BATCHING.md
- Strata KV prefetch: https://github.com/Niko1221/Strata/blob/main/docs/KV_PREFETCH.md
- llama.cpp: https://github.com/ggml-org/llama.cpp
- vLLM: https://docs.vllm.ai/en/latest/
- SGLang: https://github.com/sgl-project/sglang
- TensorRT-LLM KV cache: https://nvidia.github.io/TensorRT-LLM/latest/features/kvcache.html
- ExLlamaV3: https://github.com/turboderp-org/exllamav3
- KTransformers: https://github.com/kvcache-ai/ktransformers
