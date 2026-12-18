# CRazy AI

CRazy AI is the experimental runtime and storage-engine track for CRAI.

The goal is to build a Windows-native, Rust-first execution platform that owns model lifecycle, memory placement, inference scheduling, and CRAI-specific storage primitives.

## Scope

- CRAI Runtime: model lifecycle, inference requests, scheduling, cancellation, and backpressure.
- Weight Manager: GGUF/mmap access, tensor metadata, CPU RAM and GPU VRAM placement, cache and prefetch policies.
- CRAI Storage Engine: purpose-built persistent storage and Set-oriented operations for CRAI workloads.
- Set Engine: membership, deduplication, union, intersection, difference, and compact ID-set operations.
- Cognitive Workspace integration: use the existing Elasticsearch workspace for transient reasoning artifacts, evidence, and Agent collaboration.
- Existing CRAI integration: retain only the application components and contracts required to run and connect the current CRAI system.

## Non-goals

- Do not store tensor weights as ordinary Set records. Tensor payloads require contiguous, aligned, high-throughput access; Set structures manage IDs, relationships, and residency metadata.
- Do not replace Elasticsearch or SQLite before workload-based benchmarks prove a better alternative.
- Do not change or rebuild existing Knowledge generations, Items, Chunks, embeddings, BM25, HNSW, or Navigation data.
- Do not migrate model-installation, dependency-download, or environment-bootstrap scripts into the CRazy AI implementation.

## Initial architecture boundaries

| Component | Responsibility |
|---|---|
| CRAI Runtime | Inference lifecycle and resource scheduling |
| Weight Manager | Tensor location, mmap, cache, prefetch, CPU/GPU placement |
| CRAI Storage Engine | Persistent records, indexes, WAL, recovery, page/cache management |
| Set Engine | Compact sets and set algebra |
| SQLite | Existing metadata source of truth |
| Elasticsearch | Cognitive Workspace and evidence/reasoning collaboration |
| Existing CRAI services | Reused through explicit, versioned integration contracts |

## Engineering rules

1. Windows 11 is the primary and required development/runtime platform.
2. Rust is the primary implementation language.
3. Reuse a proven inference backend initially; do not rewrite tensor kernels before profiling demonstrates a need.
4. Benchmark every storage and scheduling decision against the current CRAI workload.
5. Preserve the current CRAI runtime and its data. Experimental changes stay isolated on this branch.
6. Remove installer/download utilities from this branch; retain operational, diagnostic, and test tooling only when it is required by the running application or its validation.

## First milestones

1. Inventory the current CRAI runtime and identify the smallest set of required application components and interfaces.
2. Establish reproducible baseline measurements for inference, retrieval, memory, and concurrent Agent workloads.
3. Define the Runtime API and resource ownership model.
4. Prototype Set Engine candidates and compare them with existing indexes.
5. Implement the persistent storage core only after workload and durability requirements are specified.
6. Integrate Weight Manager with the inference backend and validate correctness before performance tuning.
