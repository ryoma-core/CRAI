# CRazy AI Runtime: Reference Architecture and Adoption Matrix

Date: 2026-12-18  
Target: Windows 11 x64, Rust-first, Ryzen 9 7950X3D, RTX 4070 SUPER 12 GB, 64 GB RAM

## Decision

CRazy AI owns the runtime control plane, resource accounting, request policy, and compatibility contracts. It will not copy an entire upstream runtime or claim that a metadata allocator executes GPU kernels.

The first execution backend remains llama.cpp because the current deployment is GGUF-based and Windows-native. Other engines are architectural references and possible future adapters, not dependencies in the initial Windows build.

## Reference adoption

| Reference | Proven design area | CRazy AI adoption | Boundary |
|---|---|---|---|
| llama.cpp | GGUF loading, mmap, CPU/GPU layer placement, quantized kernels, Windows CUDA build, server/router API | First execution adapter; preserve current GGUF and server integration | Do not duplicate GGUF parsing or tensor kernels before profiling |
| vLLM | PagedAttention, continuous batching, chunked prefill, prefix caching | Paged KV ownership, capacity-aware admission, later continuous scheduler | Python/PyTorch/CUDA serving stack is not a Windows-native Rust dependency |
| SGLang | RadixAttention and reusable prefix state for agentic request patterns | Prefix identity and shared immutable KV-prefix contract | Metadata alone cannot share backend KV tensors |
| TensorRT-LLM | In-flight batching, paged KV pools, cross-request reuse, prioritized eviction/offload | Block accounting, explicit eviction policy, later prefill/decode scheduling | TensorRT engine and kernels remain NVIDIA-specific |
| ExLlamaV3 | Consumer GPU quantization, CPU offload, dynamic batching, speculative decoding | Benchmark target for local GPU workloads and optional adapter | EXL3 is not interchangeable with GGUF |
| KTransformers | Heterogeneous CPU/GPU execution and MoE expert placement | Expert residency and transfer accounting as later Weight Manager work | Research kernels are not a drop-in Rust/Windows runtime |

## Layer ownership

1. Runtime control plane (CRazy AI): lifecycle, backend selection, request identity, admission, cancellation, queue policy, normalized telemetry.
2. Resource manager (CRazy AI): explicit RAM/VRAM/pinned-memory reservations and pressure policy. Reservations are budgets, not proof of physical allocation.
3. KV policy (CRazy AI): block ownership, sequence lifetime, shared-prefix metadata, capacity accounting, future eviction decisions.
4. Execution backend: tokenization, tensor allocation, attention, sampling, GPU transfers, kernels. Backend telemetry is authoritative for physical allocations.
5. Weight manager (staged): GGUF shard inventory, mmap lifecycle, residency observations, prefetch policy. Page locking and CUDA placement require native backend integration.

## Initial implementation boundary

The runtime-core Rust library introduces:
- Backend-neutral object-safe execution contract and explicit capability flags.
- Shared cancellation and streaming event contracts.
- RAII reservations for Host RAM, Device VRAM, and pinned Host RAM.
- Bounded paged-KV metadata allocator with sequence ownership and aligned shared-prefix references.
- Bounded priority scheduler with aging, FIFO tie-breaking, cancellation, and per-class telemetry.
- Model lifecycle state machine with operation IDs, stale completion protection, and generation tracking.

The KV allocator is metadata/ownership only. It does not allocate CUDA memory, mutate llama.cpp KV tensors, or claim PagedAttention compatibility. An adapter may map these operations to real backend allocations only after safe ownership integration.

## Integration sequence

1. Keep the existing CRAI RuntimeManager as the production admission/model-router path while the new library is developed independently.
2. Add a llama.cpp adapter over the existing local endpoint; compare lifecycle and generation behavior against the current manager.
3. Feed actual backend memory/KV telemetry into resource accounting. Never substitute planned bytes for observed bytes.
4. Benchmark the current llama.cpp build against ExLlamaV3 only after exact model architecture and quantization support are confirmed.
5. Implement prefill/decode scheduling and cache reuse only when the backend exposes the required primitives.
6. Consider native CUDA execution only after end-to-end profiles show the adapter boundary is the measured bottleneck.

## Correctness gates

- Resource reservations never exceed configured capacities and release on all exit paths.
- KV blocks are not reused while referenced by any sequence.
- Prefix sharing is block-aligned and immutable; mutation requires backend copy-on-write.
- Cancellation is propagated and observed by adapters.
- Backend capability claims are explicit and tested.
- Physical memory/KV metrics come from live backend telemetry.
- Windows-native CI and target-hardware inference tests pass before production integration.

## Primary upstream references

- llama.cpp server and router API: https://github.com/ggml-org/llama.cpp/tree/master/tools/server
- vLLM architecture and feature documentation: https://docs.vllm.ai/en/latest/
- SGLang runtime architecture: https://github.com/sgl-project/sglang
- TensorRT-LLM KV cache system: https://nvidia.github.io/TensorRT-LLM/latest/features/kvcache.html
- TensorRT-LLM in-flight batching and scheduler: https://nvidia.github.io/TensorRT-LLM/1.3.0/features/paged-attention-ifb-scheduler.html
- ExLlamaV3: https://github.com/turboderp-org/exllamav3
- KTransformers: https://github.com/kvcache-ai/ktransformers
