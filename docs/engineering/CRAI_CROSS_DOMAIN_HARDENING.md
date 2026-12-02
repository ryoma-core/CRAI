# CRAI Cross-Domain Hardening Status

Baseline: `master` at the parent of this change. This document distinguishes implemented source-level foundations from capabilities that still require deeper implementation or runtime proof.

## 1. Knowledge Intelligence
- Existing: indexed canonical/alias entity resolution, bounded fuzzy candidate discovery, evidence-backed graph traversal, valid-time filtering, and provenance-preserving multi-hop paths.
- Added in this cycle: a length-normalized geometric-mean path confidence signal. The minimum edge confidence remains available as the conservative bottleneck; the new score is a ranking heuristic, not a calibrated probability.
- Remaining: calibrated confidence against labeled data, richer temporal contradiction handling, and large-graph traversal benchmarks.

## 2. Query & Reasoning
- Existing: explicit-list query decomposition, adaptive candidate budgets, capability-aware BM25/ANN/Graph/Temporal/Symbol routing.
- Added in this cycle: a dedicated temporal-intent adaptive retrieval profile.
- Remaining: learned/dynamic planning, explicit multi-hop subgoal dependency planning, and answer-level evidence verification benchmarks.

## 3. Project Engineering
- Existing: syntax-derived structured CFG, path conditions, local data flow, heuristic taint, direct-call indexing, and interprocedural backward slicing.
- Added in this cycle: explicit local Rust reference bindings are surfaced as reference-alias dependencies and covered by a regression test.
- Remaining: heap/field/index points-to analysis, borrow/lifetime-aware aliasing, macro expansion, trait/dynamic dispatch, and cross-crate resolution. The analysis remains conservative and syntax-based.

## 4. DAG Scheduler
- Existing: persistent worker, durable dispatch records, lease owner/epoch fencing, retry deadlines, stale-run recovery, resource-aware parallelism, dependency-cycle detection.
- Remaining: multi-process stress testing, worker crash injection across every dispatch transition, and scheduler fairness under large project counts.

## 5. Multi-Agent
- Existing: Architect/Developer/Reviewer/Tester roles, independent runtime/model fingerprint checks, specialist evidence validation, and arbitration.
- Remaining: measured arbitration quality on adversarial/conflicting fixtures, calibrated confidence, and process-level failure isolation under real model runtimes.

## 6. Cross-System Ledger
- Existing: append-only SHA-256 hash chain, atomic writes, idempotent producer keys, concurrency tests, and tamper detection.
- Added in this cycle: successful integrity verification returns a deterministic read-only event-count projection with source/type counts and a rowid resume cursor. It does not execute events or mutate external systems.
- Remaining: persisted projection checkpoints, atomic projection materialization, incremental rebuild from a verified cursor, and reconciliation against producer-side state.

## 7. Cognitive Memory
- Existing: hierarchical memory, provenance-gated promotion, deterministic consolidation, lexical/context-action similarity links, conflict detection, and retention weighting.
- Remaining: embedding-backed semantic similarity, safe semantic merge policies, contradiction resolution at scale, and longitudinal experience-learning evaluation. Source experiences must remain independently auditable.

## 8. Self-Repair
- Existing: failure classification, bounded/deduplicated repair attempts, strategy history, cancellation/policy guards, and audit lineage.
- Remaining: verified patch execution/rollback coverage, policy-learning evaluation, and fault-injection E2E across interrupted repair stages.

## 9. Asset Agent
- Existing: Windows Job Object CPU hard cap, job-memory ceiling, active-process cap (default 16, configurable from 1 to 1024), suspended-process assignment, fail-closed quota attachment, and Linux resource-limit/cgroup support.
- Remaining: filesystem and network isolation, restricted-token/AppContainer policy, process-tree crash recovery, and hostile-child escape testing. Resource quotas alone are not a complete security sandbox.

## 10. Game Development
- Existing: Blender generation/QA scripts, GLB validation, Bevy runtime/import checks, and asset-promotion gates.
- Remaining: repeatable Blender-to-Bevy E2E on the target Windows environment, representative animation/physics fixtures, and gameplay/multiplayer regression harnesses.

## 11. Runtime
- Existing: primary/failover model routing, health probes, lease-drained profile switching, rollback on target-load failure, and recovery detection.
- Remaining: long-running failover soak tests, resource accounting across concurrent model profiles, and recovery behavior during process/host termination.

## 12. UI & Observability
- Existing: bounded cross-system trace aggregation, audit/ledger integrity, and a ProjectTracePanel with read-only event playback controls under an explicit evidence-only replay contract.
- Remaining: richer cross-domain filtering and correlation, deterministic read-model reconstruction, and separately authorized user-triggered reruns. Trace inspection must never imply permission to replay side effects.

## OCI validation checklist
Run the repository's existing test harness on the target OCI checkout after pulling this commit. At minimum, capture:
- Backend formatting, locked dependency check, and complete Rust unit/integration test results.
- Asset Agent Rust tests on the supported OCI/Linux target; Windows Job Object CPU, memory, and active-process limits require Windows validation.
- Frontend production build.
- Blender/Bevy E2E only on a host with the required Windows/Blender/Bevy runtime installed.

A CI pipeline skipped by `[skip ci]` is not test evidence. A pipeline rejected for quota exhaustion is also not a code test result. Record the exact command, exit code, commit SHA, and artifact/log path for each executed suite.
