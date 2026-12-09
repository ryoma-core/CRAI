# CRAI Implementation Status: 2026-12-08

All implementation changes in this increment were committed directly to `master`. Commit messages use `[skip ci]` as configured by the project. This document separates implemented behavior from acceptance work that still needs a real runtime.

## 1. Asset Intelligence: runtime semantic relation pass

Implemented:

- Existing heuristic Subject / Predicate / Object extraction and lexical cross-source relation graph remain as candidate-generation layers.
- Added a runtime NLI pass through the configured OpenAI-compatible chat completion endpoint.
- The model classifies directional entailment, reverse entailment, mutual entailment, contradiction, or neutral.
- Model relations are stored separately with `analysis_method=runtime_nli_v1` and an explicit `relation_direction`.
- Only known cross-source claim-pair IDs and finite model confidence values in [0,1] at or above 0.75 are persisted.
- The pass is bounded to 48 claims, 96 pairs per research job, 24 pairs per request, and a 45-second request timeout.
- Model failure or malformed output leaves the lexical graph intact and does not fail an already completed Research Job.
- Added a 16-case directional NLI golden dataset and a PowerShell evaluation harness reporting accuracy, macro-F1, per-class precision/recall/F1, and invalid outputs.

Important limitation: model-reported confidence is not calibrated probability. NLI relations remain proposed graph edges, not verified facts. The golden evaluation has not yet been run against the actual local model.

## 2. Cognitive Memory: persistent embedding clusters

Implemented:

- Existing action/outcome consolidation and lexical Jaccard clustering are preserved.
- When an EmbeddingProvider is configured, the latest 1,000 experience observations are embedded in batches of 32.
- Clustering uses cosine similarity, default threshold 0.82, configurable with `CRAI_EXPERIENCE_CLUSTER_COSINE_THRESHOLD` (valid range 0.50–0.99).
- Clusters are isolated by action and outcome; success and failure observations cannot merge across outcome boundaries.
- Up to three examples are retained per cluster.
- Embedding clusters are persisted in `agent_experience_embedding_consolidations`, keyed by project, source digest, and model ID. A changed source snapshot or model ID invalidates the cache.
- Repeated failure clusters with at least two observations are surfaced as failure-pattern candidates. These are recurrence signals, not causal diagnoses.
- Added a labeled embedding-pair fixture and a PowerShell calibration harness. The threshold can be tuned with `CRAI_EXPERIENCE_CLUSTER_COSINE_THRESHOLD`.

Important limitation: clustering is similarity grouping, not causal failure diagnosis. The threshold and benchmark need calibration against real CRAI experience records.

## 3. Multi-Agent: suitability and failed-specialist handoff

Existing implementation verified in source:

- Task-specific best-fit routing selects one role at a time; Developer work enters Reviewer QA first, and the handoff returns to Developer for revisions.
- Legacy `recipient_roles` preference arrays remain accepted, but only the first unique role is dispatched.
- A validated `specialist_failover` graph can route a failed specialist's finding and evidence to a replacement role. The graph rejects unknown roles, self-targets, and cycles.
- Runtime candidates are ranked by active cross-process lease count, then model identity probe latency, then endpoint URL. Atomic capacity lease acquisition remains authoritative.
- Handoffs are immutable, task-scoped, and evidence references are hash-checked when resolved.

Important limitation: this is task-metadata suitability plus runtime-load balancing, not historical specialist-success learning. Failover hands off the failed finding; it does not blindly replay the failed specialist's side effects.

## 4. DAG Scheduler: durable recovery foundation

Existing implementation verified in source:

- Expired dispatch leases are fenced and marked failed/expired.
- A background scheduler scans due failed dispatches that already have an Agent Run, claims them with compare-and-swap, increments the lease epoch, and resumes the same persisted Agent Run through the checkpointed resume path.
- Recovery renews the new lease while the resumed run is active and re-checks approval gates.
- Existing tests cover independent-pool single-winner recovery claims and process termination during an uncommitted SQLite transaction.

Added `backend/evaluation/test-dag-dispatch-recovery.py`, a destructive OCI staging harness that kills the Backend container, expires a selected dispatch lease, advances its retry time, and verifies the replacement owner resumes the same Agent Run with preserved checkpoints and at most one active owner. Outstanding acceptance: execute this harness against a disposable OCI staging task and inspect the Agent Run event history for duplicate external side effects.

## 5. Windows Infrastructure: Job Object and Supervisor

Implemented test coverage:

- Added a Windows-only Job Object active-process quota enforcement test.
- Added a Windows-only memory quota probe using a bounded Job Object memory limit and an oversized worker allocation.
- Existing tests verify finite CPU hard-cap, memory, and active-process settings and limit preservation.
- The existing AppContainer supervisor lifecycle script covers abnormal worker exit, timeout/process-tree cleanup, supervisor Job Object termination, abandoned ACL journal recovery, and exact ACL restoration.

Outstanding acceptance:

- Run the new process and memory tests on the paired Windows workstation.
- Run the CPU saturation probe and confirm actual throttling on the paired Windows workstation.
- Capture the full supervisor lifecycle report and verify every cleanup field.

## 6. Self-Repair: interrupted rollback recovery

Implemented:

- Existing rollback preflight accepts only the exact applied hash or exact original hash for each file.
- Already-restored files are skipped on retry; unknown or changed content is never overwritten.
- Added test-only, batch-scoped interruption and audit-failure hooks.
- The HTTP lifecycle test interrupts rollback after the first file restore, confirms no completion marker exists, then resumes and verifies the original files and idempotent marker.
- The same test injects audit persistence failure after file restoration, verifies compensation returns the file to its applied content, then retries rollback successfully.

Outstanding acceptance: execute the HTTP fault-injection test, then repeat against a disposable live workspace with a real process interruption and an audit/database failure. Verify the operator can inspect the incomplete state and safely resume it.

## 7. Resource Intelligence: Monitoring, Diagnosis, Orchestration

Implemented:

- Extended project resource samples additively with GPU utilization/VRAM used-total, disk throughput/queue/latency, network throughput/link utilization, selected process CPU/RAM, Agent running/queued, and LLM in-flight/queue/lease signals.
- Windows collector now uses CIM performance providers and optional `nvidia-smi`; Linux/OCI collector uses `/proc`, `/sys`, and optional `nvidia-smi`. Active Agent dispatch count is derived server-side from the durable dispatch table.
- Added explainable correlated bottleneck rules for CPU, host RAM, GPU VRAM/compute, disk I/O, LLM admission queue, and suspected network/remote-runtime path pressure.
- Added a bounded GET telemetry-history API (latest 300 samples); resource status reports telemetry freshness, current/last-known diagnosis, recommended actions, actual DAG/LLM admission actions, host pressure, and RuntimeManager admission state.
- Warning/critical diagnosis reduces DAG dispatch concurrency and applies a 120-second adaptive RuntimeManager LLM admission limit. In-flight requests are not terminated. Partial telemetry is explicitly marked and cannot clear a known pressure state; its prior decision expires on the original 120-second window.
- Host-wide LLM admission checks the worst fresh diagnosis across projects in the shared Agent SQLite database, so separate Backend processes cannot override another process's critical sample with a low local reading.
- Added deterministic diagnosis/shared-admission tests, Windows and Linux collectors, and a synthetic warning/critical orchestration smoke test. Acceptance is documented in `docs/engineering/RESOURCE_INTELLIGENCE.md`.

Important limitations:

- The diagnosis is rule-based and hypothesis-oriented, not causal proof.
- GPU counters can include unrelated processes; process attribution is aggregate by configured process names.
- Network plus runtime lease duration is labelled suspected, not proven network causality.
- Runtime lease duration is not pure inference latency. Provider-level inference latency and tokens/second are not yet collected by either collector.
- Automatic actions currently limit DAG dispatch and new LLM admissions only. Process termination, model unload, context rewriting, and GPU offload changes remain operator recommendations.
- No Windows collector, pressure-injection, two-Backend shared-admission, or OCI runtime acceptance was executed during this implementation increment.

## Follow-up implementation increment (2026-12-08)

Implemented on `master` after the initial status snapshot:

- Query & Reasoning: the bounded QueryPlan now extracts explicitly ordered prose subgoals in addition to enumerated items. Multi-hop intent increases the candidate budget and selects graph plus project-symbol routes when project context exists. Ordered connectors such as "then" / "그 다음" are not misclassified as historical-time intent. UTF-8 byte offsets are mapped back to the original string before slicing.
- Answer completeness: the response validator recognizes numbered sections, bullets, and Markdown checklists. Bullet requirements can match numbered answer headings by label; one answer heading still cannot satisfy multiple requested items.
- Cross-System Intelligence: producer reconciliation can optionally verify event_type and canonical payload SHA-256 in addition to external_event_id. The endpoint reports missing and mismatched events separately and remains read-only. Legacy ID-only requests remain supported.
- Multi-Agent: best-fit Reviewer/Tester routing can use recent 30-day terminal outcome history, with up to 200 observations per role and a minimum sample of eight. A Wilson lower confidence bound adds a conservative routing bonus; configured failover candidates are stably ranked by the same signal.
- Multi-Agent history is an execution-completion proxy, not human-adjudicated answer correctness. It must not be described as a learned quality model or calibrated specialist accuracy.

The implementation changes include focused unit tests. They have **not** been executed: manually created pipeline IID 4654 failed with `failure_reason=ci_quota_exceeded` before any job started. No formatter, compiler, or test result is implied.

## Verification status

- Changes were pushed to GitLab `master`.
- The new commits use `[skip ci]`; they therefore do not represent successful CI runs.
- The earlier manually requested pipeline IID 4486 failed before jobs ran with `failure_reason=ci_quota_exceeded`. No formatter, compiler, or test command was executed by that pipeline.
- No local Windows or OCI runtime tests were executed during this implementation increment.

## Next execution order

1. Run backend formatting and Rust tests after runner quota is restored.
2. In isolated staging, run `scripts/Test-CRAIResourceOrchestration.ps1` to verify synthetic warning/critical limits and restoration.
3. Run the Resource Intelligence Windows collector and Linux/OCI collector for at least five minutes each; validate sample freshness, CPU/RAM/GPU/disk/network/process metrics, and diagnosis transitions.
4. Apply controlled CPU and LLM queue pressure; verify DAG parallelism and adaptive RuntimeManager admission limits, then verify both recover after telemetry expiry.
5. Run two Backend instances against the shared Agent DB and verify host-wide pressure enforcement through distributed admission.
6. Run Asset NLI and Experience Embedding evaluation harnesses against the actual CRAI model endpoints; review false positives, false negatives, and class-level metrics.
7. Execute Windows Job Object memory/process/CPU tests and supervisor crash/ACL recovery on the paired workstation.
8. Run the Self-Repair HTTP fault-injection test and then the live disposable-workspace interruption/audit-failure acceptance in `docs/engineering/SELF_REPAIR_ROLLBACK_ACCEPTANCE.md`.
9. Execute OCI DAG process-kill/reclaim/resume E2E and verify same-run checkpoint continuity and exactly-one-owner fencing.
10. Execute Self-Repair live partial rollback and audit/database fault injection against a disposable workspace; verify resume, rollback lineage, and operator-visible state.


## 8. Native llama.cpp telemetry ingestion contract

Implemented in CRAI Backend:

- Added `native_runtime_telemetry` and `native_moe_layer_telemetry` tables in the Agent SQLite database.
- Added project-scoped `POST /api/projects/{project_id}/runtime/native-telemetry` and `GET /api/projects/{project_id}/runtime/native-telemetry` endpoints.
- Writes require the CRAI control token and a project `workspace.write` grant; reads require `workspace.read`.
- The ingestion contract accepts actual KV allocator capacity/usage/cell counts and K/V types, plus MoE cache capacity/residency/hit/miss/eviction/transfer/prefetch counters and bounded per-layer aggregates.
- Input validation rejects impossible byte/cell relationships, negative counters, duplicate layer IDs, and more than 256 layer records. A unique runtime-instance/timestamp key makes retries idempotent.
- Telemetry rows and per-layer records are committed in one SQLite transaction; history is bounded to the latest 300 samples.

Native patch progress on `master`:

- `0001-crai-kv-allocator-telemetry.patch` adds exact `llama_kv_cache` allocator-buffer bytes, K/V tensor bytes, and aggregate occupied/total cells.
- `0002-crai-moe-cache-telemetry.patch` exposes aggregate MoE hits, misses, CPU fallback, eviction count, upload bytes, and GPU cache buffer capacity.
- `0003-crai-context-telemetry-export.patch` adds a `llama_context` snapshot and exports it under `/props` as `crai_native_telemetry`.
- `0004-crai-moe-telemetry-synchronization.patch` protects live MoE counters and eviction snapshots with a mutex so `/props` reads do not race inference callbacks.
- The server snapshot waits for pending backend work before reading mutable KV cell occupancy. This can delay `/props` while an inference operation is in flight.
- `kv_used_bytes` represents allocated K/V tensor storage; live occupancy is reported separately through `occupied_cells` and `total_cells`. It is not a token-proportional estimate of active bytes.
- `Initialize-CraiLlamaCpp.ps1` now verifies and applies the ordered patch series against the pinned commit, supports already-applied patches, and reports patch SHA-256 values.
- Backend persistence now includes aggregate `moe_cpu_fallbacks`, including a backward-compatible SQLite column migration.

Remaining limitations:

- The patches are committed as patch files; they have **not yet been applied to a Windows checkout or compiled**. Their GitLab commits use `[skip ci]`, and no CI or CUDA build result is implied.
- KV occupancy currently covers direct `llama_kv_cache` and the `llama_memory_hybrid` attention cache. Specialized ISWA/DSA memory wrappers are not yet included in the snapshot.
- MoE counters are aggregate only. Per-layer routing/invocation/residency, resident-byte accounting, transfer duration, pinned/pageable path, and prefetch counters remain unimplemented.
- Added `scripts/Sync-CraiNativeRuntimeTelemetry.ps1` as an opt-in Windows collector. It reads the patched runtime's `/props`, requires an explicit process ID and SHA-256 model fingerprint, derives a process-lifetime runtime ID, and posts only observed fields to the project-scoped Backend endpoint. It does not start/stop a runtime or invent unavailable resident-byte, transfer-duration, prefetch, or per-layer counters.
- Collector usage requires `CRAI_CONTROL_TOKEN` and an existing project `workspace.write` grant. Use `-Once` for a single sample; without it, the script polls every five seconds.
- Native producer-to-Backend mapping, Windows CUDA build, and counter cross-check acceptance remain outstanding.

Do not label native instrumentation complete until patch application, compilation, runtime collection, and counter validation succeed.
