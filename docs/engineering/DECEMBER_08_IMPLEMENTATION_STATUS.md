# CRAI Implementation Status: 2026-12-08

All changes in this record were committed directly to `master`. Commit messages use `[skip ci]` as configured by the project.

## Implemented in this session

### 1. Asset Intelligence
- Added nullable Subject / Predicate / Object fields with an explicit heuristic parse status and additive SQLite migration.
- Added cross-source Claim relation records: potential entailment, potential contradiction, and related candidates. The current algorithm requires matching heuristic subject/predicate fields and uses token Jaccard overlap; it is not an NLI model and never changes verification status automatically.
- Claim Review now records the source SHA-256 associated with the operator's disposition. Existing review rows retain an empty digest rather than receiving invented provenance.
- Research Job detail exposes the persisted relation graph.

### 2. Cognitive Memory
- Persistent Experience Memory now emits deterministic summary clusters within each existing action/outcome group.
- Clustering uses token Jaccard similarity >= 0.55, stable SHA-256 fingerprints, and bounded examples.
- Success and failure remain separate; original experience rows are not merged or deleted. This is lexical near-duplicate clustering, not embedding-semantic clustering.

### 3. Multi-Agent
- Healthy specialist runtime candidates are ranked by active cross-process lease count, then model identity probe latency, then endpoint URL.
- The atomic capacity lease remains authoritative after ranking; the rank is advisory under concurrency.
- Added a deterministic ordering unit test. Existing role isolation, identity probes, circuit health, local semaphore, and SQLite lease renewal remain in place.

### 4. DAG Scheduler
- Existing code already has lease epochs/fencing, bounded retry backoff, recovery capacity reservation, compare-and-swap claims, and independent-pool single-winner tests.
- `backend/tests/fault_recovery.rs` contains a real child-process termination test proving SQLite rolls back an uncommitted transaction.
- A real OCI process-kill test that proves a persisted DAG dispatch is reclaimed and resumed is still outstanding.

### 5. Windows Infrastructure
- Added a Windows-only test that launches a suspended PowerShell process, assigns a one-process Job Object before resume, attempts a child process, and queries `JOBOBJECT_BASIC_ACCOUNTING_INFORMATION` to assert the active-process ceiling is enforced.
- Existing tests inspect configured CPU/memory/process limits and verify limits survive interactive-process preservation.
- The new test has not been executed on the paired Windows workstation. Memory/CPU saturation and full supervisor crash/ACL recovery still require live Windows acceptance.

### 6. Self-Repair
- Existing rollback implementation supports exact-hash preflight for both still-applied and already-restored files, resumable interrupted rollback, hash-guarded compensation, idempotent rollback markers, and audit/lineage persistence.
- The Windows/OCI operational fault-injection path and operator-intervention workflow still need end-to-end execution evidence.

## Verification status

- GitLab master head after this work: `56c58d9d8a30202a153ed5e51c8e8ccefb15bc07`.
- A manually requested GitLab pipeline (pipeline IID 4486) was created for commit `8dab2f0a`, but GitLab rejected all three jobs immediately with `failure_reason=ci_quota_exceeded`. No formatter, compiler, or test command ran in that pipeline.
- The commits after `8dab2f0a` are not covered by that pipeline.
- No Windows Job Object test, supervisor lifecycle test, OCI process-kill test, or live Research Job flow has been executed in this session.

## Next acceptance sequence

1. Restore GitLab runner quota or run `cargo fmt --all -- --check`, `cargo test --locked`, and the Asset Agent Windows-target checks in the Windows workstation.
2. Execute the Windows Job Object active-process overrun test and the supervisor lifecycle acceptance script; capture the JSON report and verify exact ACL restoration and process cleanup.
3. In OCI staging, terminate the Backend process during a persisted running DAG dispatch, wait for the lease-expiry/recovery worker, and verify exactly one replacement owner resumes the same Agent Run/checkpoints without duplicate task execution.
4. Run Self-Repair rollback failure injection against a disposable workspace, including interruption after one file restore and an audit/database failure, then verify idempotent resume and the original file hashes.
5. Replace lexical claim/memory candidate heuristics with independently evaluated semantic models only after a labeled dataset and false-positive/false-negative measurements exist.
