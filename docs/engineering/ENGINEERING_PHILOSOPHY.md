# CRAI Engineering Philosophy

## Purpose

CRAI optimizes for correct work completed with the lowest reasonable total execution cost. The goal is not minimum memory usage, maximum bit-packing, minimum polygon count, or the most sophisticated algorithm in isolation.

The governing principle is:

> Minimize unnecessary work and data movement while preserving correctness, required quality, predictable behavior, and maintainability.

## Practical cost model

Evaluate the relevant cost dimensions together:

- CPU work: instructions, algorithmic complexity, branches, repeated passes, recomputation.
- Data movement: reads, writes, copies, serialization, deserialization, format conversion, cache misses.
- Memory: working-set size, allocation rate, fragmentation, peak resident memory, paging and OOM risk.
- Coordination: locks, atomics, scheduling, synchronization, context switches.
- I/O: filesystem, database, network, GPU upload and readback.
- GPU work: geometry processing, shader work, texture bandwidth, draw submission and synchronization.
- Quality: correctness, retrieval recall, visual fidelity, animation deformation and target-runtime compatibility.

These dimensions are not interchangeable. Saving memory is not automatically a performance win if it adds multiple CPU passes, copies, compression/decompression, chunk assembly, or synchronization.

## Rules for choosing an implementation

1. Start with the simplest correct algorithm and a representative workload.
2. Estimate asymptotic complexity, but also account for constants, data distribution, locality, allocation and I/O.
3. Prefer one-pass processing when the working set comfortably fits the available resource budget.
4. Do not split, serialize, merge, reconstruct and split the same data repeatedly merely to lower peak memory.
5. Use streaming or bounded batches when the full working set risks paging, OOM, unacceptable latency, or resource contention. Keep each item in its useful representation and avoid redundant materialization.
6. Reuse computed results only when cache lookup, invalidation and storage costs are lower than recomputation.
7. Avoid copying owned buffers when borrowing, moving ownership, shared immutable storage or direct streaming is correct and measurably cheaper.
8. Choose data structures for the actual operation mix and scale. Do not select a theoretically advanced structure without workload evidence.
9. Optimize the hot path first. Do not complicate cold paths for negligible gains.
10. Measure before and after with representative data. Report throughput, latency distribution, CPU time, allocation/bytes moved and peak memory where relevant.

## Binary and compact representation

Binary-oriented representation is a tool, not a universal style requirement.

- Use bit flags for independent, simultaneously valid flags with a stable compact representation.
- Use enums or explicit state machines for mutually exclusive states and invalid-transition prevention.
- Prefer fixed-width integer IDs in hot internal paths when their range and lifecycle are well-defined.
- Binary literals such as \`0b0000_0100\` are welcome when they make bit meaning visible.
- Keep JSON, TOML and readable text at configuration, API, diagnostic and interoperability boundaries where they are useful.
- Do not introduce packed structs, \`unsafe\`, manual bit packing, custom binary protocols or \`#[repr(C)]\` solely because they look lower-level. Require a concrete layout/ABI need or benchmark evidence.
- Never sacrifice type safety, validation, forward compatibility or debuggability for a speculative byte saving.

## What must not be optimized away

Correctness and required semantics are hard constraints, not optional costs.

Do not remove or weaken:

- input validation, bounds checks or overflow handling without a proven safe replacement;
- synchronization required by the memory model;
- authorization, path confinement, integrity hashes or transaction boundaries;
- deterministic ordering where callers depend on it;
- retrieval recall or relevance without an explicit quality trade-off;
- geometry needed for silhouette, deformation, collision, close-up detail or animation;
- normals, UV seams, tangents, skin weights, morph targets or material boundaries needed by the target;
- crash recovery, idempotency, auditability or reproducibility.

## Agent workflow

Before implementation, Developer must state the workload, data size, expected hot path, candidate representation and correctness constraints. Reviewer must challenge unnecessary passes, allocations, conversions, over-generalization and unsafe assumptions. Tester must verify behavior and measure representative workloads. Architect resolves trade-offs when CPU, memory, quality and complexity conflict.

An optimization claim is complete only when the benchmark or structural evidence is recorded. If measurement is unavailable, label the change as an unverified optimization hypothesis.
