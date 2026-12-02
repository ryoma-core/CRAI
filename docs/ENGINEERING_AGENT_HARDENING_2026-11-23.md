# Engineering Agent Hardening: 2026-11-23

This record describes implementation work on the CRAI master branch. It is a code-change record, not a claim of runtime verification.

## A. Cross-System Ledger

Implemented:
- External event ingestion now begins with SQLite `BEGIN IMMEDIATE`, reserving the writer slot before reading the idempotency key or the project's previous hash.
- Concurrent writers across independent backend processes therefore serialize before observing the ledger head. A duplicate request that waits for the first transaction can return the committed event identity as an idempotent replay; distinct events append against the latest committed hash.
- Added two-connection WAL-mode regression coverage for concurrent distinct appends and same-key idempotent replay. The tests assert a single linear hash chain and exactly one row for a duplicate event.
- Trusted internal append operations remain part of their caller-owned transaction. Existing call sites write their domain/audit row before appending the ledger event, so they already hold the SQLite writer reservation before the ledger reads.

Remaining:
- Exercise the concurrency tests against the actual backend database file and multiple backend processes.
- Consider a bounded retry/503 policy for writer-lock timeouts rather than exposing every exhausted busy timeout as a generic server error.
- Add fault injection for process termination between domain write, ledger append, and transaction commit.

## B. DAG Scheduler

Implemented:
- Ready tasks are ordered deterministically by configured priority (descending), then direct pending downstream unlock impact (descending), then task ID.
- Topological waves use the same deterministic priority ordering.
- Existing dependency validation continues to reject malformed metadata, duplicate/missing dependencies, and tasks downstream of invalid nodes. Kahn's topological pass reports cycle members and cycle-dependent tasks.
- Active capacity counts claimed/running dispatches with a finite, unexpired lease. The non-expiring lease sentinel represents an approval-paused run and is excluded from active Worker capacity.
- Each dispatch receives a unique fencing token derived from the stable worker identity. Lease renewal and dispatch failure updates require the exact token, so an old worker cannot mutate a newer owner's lease.
- Expired claims that never created an Agent Run receive bounded retry backoff: 30, 60, then 120 seconds. Their task can be returned to planned only under the existing bounded-attempt policy.
- Expired dispatches that already reference an Agent Run also receive a fresh bounded `retry_after_unix` deadline when they transition to failed. Previously, a NULL or stale retry timestamp could leave the checkpointed run permanently ineligible for the persistent recovery worker.
- Stale Agent Runs are now scanned by the persistent DAG worker for enabled projects. Recovery atomically marks the run, dispatch, and task failed while preserving checkpoints; the worker then claims the failed dispatch with a fresh token and invokes the persisted resume path.
- Resume dispatch claims now transition failed to claimed with compare-and-swap semantics, then to running only when the exact recovery token matches. Manual resume accepts failed or approval-paused sentinel leases, but rejects a live finite lease. Concurrent workers cannot repeatedly claim the same failed row while the first resume is starting.
- Stale Agent Run recovery retries also use bounded 30/60/120-second backoff and stop after the configured attempt limit.
- Ready recovery dispatches reserve scheduler capacity ahead of new work. The recovery loop also checks live per-project capacity before each claim, preventing resumed runs from exceeding the configured parallelism.
- Expired dispatches linked to an Agent Run are not replayed as new work; the persisted Agent Run resume/checkpoint path remains the recovery mechanism.
- Expiration transition, retry timestamp, task requeue/failure, and dispatch history updates execute in the existing SQLite transaction.

Remaining:
- Validate the lease/restart/retry behavior with process-kill and concurrent-worker fault injection.
- Add explicit scheduler metrics and operational visibility for starvation, lease churn, and retry exhaustion.
- The stale-run recovery threshold remains the configured one-hour execution window plus five-minute grace; it is not immediate process-death detection.
- The retry delay is intentionally bounded and currently fixed rather than user-configurable.

## C. Multi-Agent Collaboration

Implemented:
- Reviewer and Tester retain separate role-scoped requests and durable role-state records.
- Their structured findings are parsed independently and combined through the existing cross-role consensus logic.
- Specialist evidence grounding now requires each locator and SHA-256 digest to appear together in one structured tool-result object; model-authored prior prose alone cannot establish a file/hash pair.
- Developer arbitration verdicts must cite at least one artifact attached to the exact finding they resolve, and every additional citation must belong to the same consensus topic. This prevents a verdict from borrowing an unrelated specialist's evidence or introducing a model-only citation.
- After Developer follow-up actions, CRAI now runs a second Reviewer and Tester pass against the post-change state.
- The post-change pass is read-only: it cannot emit workspace write actions.
- The review verdict is evidence_consistent only when both roles return validated, non-empty findings and the consensus has no conflicting topics. Missing, empty, invalid, or conflicting findings produce not_verified.
- The result is appended to Agent Run feedback and persisted with the other execution evidence.
- Finalization now blocks `completed` when an applied Patch Batch lacks a consistent independent review or executable proof. Both evidence records must be newer than the latest applied Patch Batch. Missing evidence leaves the run at `awaiting_user_verification`; explicit conflicting findings or failed execution leave it `failed`.
- A successful Toolchain execution is accepted as executable proof at finalization. An attached Compiler Check is persisted as post-run evidence but does not silently mark the task verified or completed.

Remaining:
- Reviewer/Tester model/runtime separation is configurable and identity-observed, but the user must configure genuinely distinct model endpoints to obtain model-level independence.
- The Tester consultation is not itself a compiler or runtime test. Actual execution evidence must still come from the permission-gated compiler/toolchain/asset verification paths.
- Expand integration coverage for combinations of multiple Patch Batches, Toolchain Jobs, Asset Jobs, and attached Compiler Checks.

## D. Project Engineering

Implemented:
- Existing project manifest, semantic scan, symbol/dependency graph, impact query, compiler-check, multi-file Patch Batch, approval, hash validation, audit, and rollback paths remain the underlying engineering workflow.
- Symbol impact now includes a heuristic risk tier (low, medium, high, critical) based on bounded incoming-reference and impacted-file counts.
- Impact analysis follows reverse file dependencies from direct symbol-reference files to estimate transitive dependent files. Direct and transitive counts are reported separately.
- File dependency resolution now recognizes C/C++ include paths, TypeScript/JavaScript relative imports, Rust `mod` declarations, and local Rust `crate::`/`self::`/`super::` use paths when resolution is unique.
- Unresolved source-module references, ambiguous symbol definitions, and high/critical fan-out explicitly require manual review.
- The response states that the assessment is based on static references and heuristic path resolution, not compiler-grade resolution or a guaranteed blast-radius estimate.

Remaining:
- Static analysis still cannot fully resolve dynamic dispatch, macros, conditional compilation, generated code, or all package/build-system aliases.
- Broaden language/build-system semantic coverage and add real project fixtures for impact precision/recall.
- Keep explicit approval and rollback requirements for workspace writes.

## E. Asset Agent

Implemented:
- Existing Blender structural QA continues to inspect mesh geometry, UVs, material slots, skin weights, armature binding, and sampled animation deformation.
- QA now detects non-finite mesh vertex coordinates and non-finite world transforms.
- Degenerate polygons are reported as warnings.
- Material image-texture references are inspected. Missing external image files that are neither packed nor generated are reported as errors.
- An independent GLB 2.0 validator checks the container length, JSON/BIN chunk layout, JSON asset version, buffer and bufferView bounds, embedded image references, texture source indexes, and material texture indexes.
- Every validated GLB receives a SHA-256 content identity and is stored under `.crai/assets/sha256`. Existing content is reused through a filesystem hard link when supported, with a verified copy fallback.
- GLB validation reports are uploaded and carried into Bevy reload evidence. Retries clear stale output artifacts before generation.
- Internal `.crai` directories are excluded from project semantic scans, evidence collection, snapshots, and source indexing so the content store does not become project source input.
- The report exposes geometry/transform/texture counters and explicitly states that visual quality and target-engine import are not established by Blender scene QA alone.
- Existing Asset Action idempotency keys prevent a resumed Agent Run from creating duplicate jobs for the same action key. This is action-level idempotency, not global content-addressed deduplication.
- Linux memory-budget discovery now takes the minimum finite `memory.max`/`memory.limit_in_bytes` across the process cgroup and its ancestors, rather than trusting only the leaf cgroup. The resulting limit is applied through `RLIMIT_AS` (virtual address space), not an RSS/physical-memory cgroup cap; `RLIMIT_CPU`, `RLIMIT_NOFILE`, `RLIMIT_CORE`, `PR_SET_NO_NEW_PRIVS`, and process-group termination remain separate controls.

Remaining:
- Add perceptual/visual quality scoring and explicit mesh/material/texture budgets.
- Add revision-aware lineage so a changed asset can be compared with its prior version and dependent scenes.
- Validate the GLB validator and content store under actual Windows filesystem conditions and Bevy import workloads.

## F. Experience Memory and Cognitive Core

Implemented:
- Project memory search now weights memory type, memory key, and content separately, then applies a bounded 90-day recency decay.
- Cognitive experience recall now weights category, decision, tags, situation, rationale, outcome, confidence, recency, and classified outcome rather than using raw token frequency alone.
- Successful experiences are marked reusable only when their preconditions match; failed/unresolved experiences are surfaced as anti-patterns. Low-confidence examples are excluded from cognitive context.
- Cognitive experience search/create/delete endpoints are now routed. Individual deletion is explicit; no automatic deletion or silent preference inference is performed.
- Project memory upserts now return the stable persisted record ID, and a permission-checked DELETE route removes one project memory record with an atomic audit event.
- Existing project-scoped repair strategy memory continues to retain failure classes, attempted strategies, and verified/unresolved outcomes.
- Existing user-authored Personality, Philosophy, Communication, and Boundaries profile remains explicit and takes precedence over inferred experience examples.

Remaining:
- Add end-to-end evaluation fixtures proving successful strategies are recalled for relevant tasks and failed strategies are not blindly repeated.
- Improve project/task/run linkage for every learned experience and add bulk retention/export controls; individual experience deletion is now available.
- Avoid converting one-off outcomes into permanent user preferences without explicit confirmation or repeated evidence.

## Verification record

- Added/updated unit tests for DAG priority ordering, cycle propagation, retry backoff, lease-owner fencing, unique active dispatch constraints, single-winner recovery claims, recovery-capacity reservation, approval-paused capacity exclusion, stale-run dispatch recovery, independent post-change review verdicts, completion-gate outcomes, transitive impact, GLB structural validation/content reuse, internal-directory exclusion, and outcome-aware memory ranking.
- Updated Blender QA logic but did not run it inside Blender.
- GitLab commits were made directly to master; commit messages include [skip ci] as requested.
- CI pipelines were intentionally skipped. Rust tests, formatter, Python checks, Blender execution, GLB validator tests, Bevy reload, and Windows process-restart fault injection have not been run on this revision.
- Treat all new behavior as implemented but unverified until the corresponding tests are executed.
