# CRAI Practical Performance Engineering Policy

## Scope

Applies to Rust backend, C++/Rust systems components, Knowledge Pipeline, DAG Scheduler, Agent Runtime, event/message paths, database access, embedding and retrieval.

## Priority order

1. Correctness, security and data integrity.
2. Reduce total work: avoid repeated scans, recomputation and redundant conversions.
3. Reduce data movement and allocation on measured hot paths.
4. Keep memory use within a safe working-set budget.
5. Improve parallelism only when useful work exceeds coordination overhead.
6. Preserve maintainability and observability.

Memory reduction is a constraint-management technique, not the primary objective. Do not trade a small memory reduction for several extra full-corpus passes or repeated encode/decode cycles.

## Required design questions

- What is the real input size and distribution: typical, p95 and worst case?
- What is the algorithmic complexity and what dominates its constant factors?
- Can the operation run in one pass?
- Does it materialize the same data more than once?
- How many allocations, copies, parses and serializations occur per item?
- Is the selected collection appropriate for lookup, iteration, insertion and deletion?
- Does the hot path fit cache reasonably, and is pointer chasing avoidable?
- Is concurrency reducing wall-clock time or merely increasing contention?
- What is the bounded working set and what happens under memory pressure?
- What correctness, security, consistency and recovery guarantees must remain?

## Preferred techniques, conditionally

- Reuse buffers and reserve capacity when size estimates are credible.
- Borrow or move data instead of cloning when ownership permits.
- Use slices, iterators and streaming readers to avoid duplicate whole-corpus materialization.
- Batch external calls when fixed request overhead dominates, but do not batch so much that latency or memory becomes harmful.
- Use arenas or pools for many short-lived similarly-sized allocations only after profiling.
- Use SoA/AoS according to the access pattern, not as a blanket rule.
- Use SIMD only for suitable data-parallel kernels and verify compiler output or measured benefit.
- Use atomics/lock-free structures only when the synchronization design is proven correct and contention measurements justify the complexity.
- Use bitsets/bit flags for dense bounded state sets, not arbitrary business objects.
- Keep IDs compact in internal hot paths while retaining stable external identifiers at boundaries.

## Explicit anti-patterns

- Full dataset -> arbitrary shards -> reassemble -> transform -> shard again.
- JSON -> struct -> JSON -> another struct when no boundary requires the conversions.
- Cloning large vectors/maps to preserve convenience when a borrow or ownership transfer is possible.
- Recomputing hashes, parses, embeddings or derived metadata without checking stable cache identity.
- Replacing a simple linear scan with a complex index for tiny collections without benchmark evidence.
- Over-parallelizing small tasks or creating excessive worker/message overhead.
- Replacing safe code with unsafe code without a demonstrated benefit and a safety proof.
- Packing every Boolean into bits regardless of state semantics.
- Optimizing allocations while increasing CPU time or tail latency substantially.

## Benchmark contract

Record, where applicable:

- workload fixture and dataset size;
- warm/cold cache conditions;
- throughput and p50/p95/p99 latency;
- CPU time and wall-clock time;
- allocation count/bytes and peak resident memory;
- bytes read/written or copied when measurable;
- result correctness and output equivalence;
- baseline, candidate, environment and command.

Use Criterion for Rust microbenchmarks and workload-level tests for end-to-end behavior. Use Windows Performance Recorder/Analyzer (WPR/WPA) for CPU, scheduling, memory, and I/O attribution. A microbenchmark alone does not prove system-level improvement.

## CRAI-specific focus

- DAG Scheduler: queue/claim complexity, lock contention, lease correctness, bounded worker overhead.
- Agent Runtime: avoid repeated message conversion and unnecessary context copies; preserve isolation and authorization.
- Knowledge Pipeline: incremental source identity and content hashes; do not rebuild unchanged documents.
- Embedding: reuse only when chunk identity, content and embedding model identity match.
- ANN: compare exact and approximate results; measure Recall@K, latency, build time and index size.
- Database: prepared statements, appropriate indexes, bounded transactions and no N+1 access patterns.
- Event system: compact envelopes only on measured high-volume paths; preserve schema evolution and traceability.

## Acceptance

A change must pass correctness tests first. Performance claims require repeatable measurements. If a proposed optimization increases complexity but has no demonstrated workload benefit, keep the simpler implementation.
