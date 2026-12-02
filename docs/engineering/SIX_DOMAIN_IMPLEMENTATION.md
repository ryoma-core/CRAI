# CRAI Six-Domain Engineering Core

This document records the first coordinated implementation increment for the six core domains. It is an implementation note, not a claim of production validation.

## 1. Knowledge Intelligence

Implemented:
- Persisted typed entities and typed relations in the Agent database.
- Stable caller-supplied identity_key; display-name equality does not merge entities.
- Alias retention across updates.
- Valid-time interval (valid_from_unix, valid_to_unix) and observed-time (observed_at_unix).
- Evidence-adjusted relation confidence. The initial deterministic policy multiplies extraction confidence by the source claim status factor: verified 1.0, unverified 0.5, conflicted 0.25; rejected claims are not admitted.

Endpoints:
- POST /api/knowledge/graph
- GET /api/knowledge/graph?entity_type=...&as_of_unix=...&limit=...
- GET /api/knowledge/entities/resolve?name=...&entity_type=...
- GET /api/knowledge/graph/search?q=...&as_of_unix=...&limit=...
- GET /api/knowledge/graph/traverse?q=...&depth=2&as_of_unix=...&limit=...

Ingest requires source claim IDs and stable entity identity keys. Entity resolution performs exact canonical-name/alias matching and can optionally return bounded fuzzy candidates (normalized edit similarity >= 0.82); fuzzy candidates are never automatically merged. Graph search performs bounded lexical substring matching and expands matching entities to temporally valid, non-rejected claim-backed relations; it is not semantic retrieval. Chat retrieval additionally injects up to two verified relation evidence items selected from bounded multi-hop paths into the existing A# acquisition citation namespace, retaining the full path, source URL, source digest, claim ID, evidence reference, valid-time interval, and conservative path-confidence bottleneck. The bounded traversal endpoint performs bidirectional breadth-first discovery to depth 1-3, returns one shortest path per reached entity, and preserves relation direction, temporal validity, claim status, source digest, and evidence reference. Each path reports its minimum relation confidence as a conservative bottleneck and mean relation confidence; neither is presented as a calibrated path probability. The Intelligence Workspace exposes this traversal with depth selection and safe HTTP(S) source links. It caps seed entities, scanned edges, and returned paths, and reports truncation. Entity extraction remains an upstream responsibility; the API does not perform NER or fuzzy identity inference. Confidence factors are policy weights, not calibrated probabilities.

## 2. Query & Reasoning

Implemented:
- Deterministic intent-aware reasoning plan with bounded step dependencies.
- Plan is injected into the system context and retained in retrieval-run metadata.
- Adaptive candidate budget for the existing BM25/ANN hybrid path.
- Existing claim/evidence verification and answer evaluation remain authoritative.

The AdaptiveRetrievalProfile changes BM25/ANN candidate breadth. RetrievalRoutePlan recommends BM25/ANN/Graph/Temporal/Symbol channels from query intent and runtime capabilities, and persists recommendations and unavailable channels in retrieval-run metadata and the retrieval_completed hook event. BM25 remains the baseline; ANN is selected only when its index is usable. Graph routing now gates the bounded, claim-backed graph enrichment in acquisition context; it remains a distinct context pass rather than part of the BM25/ANN candidate trace. Temporal routing now executes the bounded Knowledge Graph query with historical valid-time intervals included; non-temporal graph requests remain restricted to currently valid relations. Symbol routing is executed when project context is present: the chat path checks `workspace.read`, calls the bounded `search_project_symbols` workspace index query, and injects returned definitions as navigation evidence. The result is persisted as `symbol_search` in retrieval-run metadata. It is a separate workspace-context pass, not a BM25/ANN candidate hit; callers must not interpret symbol definitions as proof of runtime behavior. The reasoning plan is guidance; metadata distinguishes recommended work from steps proven to have executed.

## 3. Project Engineering

Implemented:
- Rust AST-based local variable data-flow edges.
- Heuristic taint propagation from selected request/input/environment sources to selected process, SQL, file, and network sinks.
- Syntax-derived CFG nodes and branch edges for if/else, match arms, loops, labeled break/continue, return exits, and backedges.
- Closure and async-block bodies receive independent CFG scopes and exit boundaries, including their own `return` and `?` residual-return paths; nested scopes receive distinct deterministic identities.
- Taint propagation and direct-call attribution now isolate Closure/async-block execution scopes, retain captured taint conservatively, and prevent nested local taint from leaking into the enclosing function.
- CFG labels and taint path conditions preserve source predicates and match patterns, including loop conditions and match guards.
- Match CFG models ordered pattern fallthrough and routes a failed arm guard to the next pattern test instead of treating every arm as an independent selector branch.
- Let-else CFG evaluates the initializer before the pattern branch, separates success/failure predicates, and carries the successful pattern condition through the remainder of its lexical block.
- Short-circuit `&&` / `||` expressions model conditional RHS evaluation with explicit path predicates; the `?` operator models success continuation and residual early-return edges.
- Return and break expressions evaluate their value-producing subexpressions before terminal control-flow edges.
- Taint findings and interprocedural call-site records preserve short-circuit RHS predicates, so conditionally evaluated calls and sinks retain their control dependency.
- Data-flow edges, direct call-site records, and interprocedural argument-to-parameter edges retain distinct branch path conditions; ambiguous same-named impl methods are excluded rather than guessed.
- Function-scoped backward slice over recorded local data dependencies from tainted sink variables; same-named variables in different functions are not merged.
- Direct named-call argument-to-parameter edges support interprocedural backward propagation within a parsed file and unique direct-call matches across indexed workspace files.
- Workspace scans persist the report alongside existing semantic analysis.

Endpoint:
- GET /api/projects/{id}/program-analysis

Current limits:
- Rust only.
- CFG and path predicates are syntax-derived, not compiler-lowered or path-feasibility-proven; implicit drop/unwind edges and macro expansion are not modeled.
- Taint findings are review candidates, not confirmed vulnerabilities; branch merges use conservative may-taint semantics.
- Explicit reference aliases are tracked, but heap/field/index aliasing, ownership-sensitive points-to analysis, trusted sanitizer semantics, macro expansion, trait dispatch, generic monomorphization, and cross-crate call resolution remain outside the model.
- Interprocedural slicing currently resolves direct named functions and unique direct named workspace calls; it is not a general arbitrary program-slicing engine.

## 4. DAG Scheduler

Existing foundations retained:
- Resource telemetry and resource-aware parallelism policy.
- Lease-backed dispatch, fencing, retries, and recovery.
- Dependency cycle rejection during task scheduling and replanning.

Added:
- Ready-task response now reports blocked tasks, dependency-cycle state, missing dependency references, expired leases, and scheduler stall candidates.
- Cycle detection uses Kahn's topological algorithm.
- A dependency stall is not mislabeled as a runtime mutex deadlock.
- Cycle membership uses iterative depth-first traversal, so a deep project dependency graph does not consume the backend process call stack.
- Dispatch attempt and plan revision counters reject integer exhaustion rather than saturating or overflowing into ambiguous history.
- Active-dispatch capacity conversion is saturating across platform pointer widths, including extreme database counts.
- Claim cycles acquire SQLite's writer reservation before reading lease state, serializing concurrent claim decisions across backend processes.

The scheduler diagnostics identify dependency cycles and stalled/expired-lease conditions. A separate authenticated runtime endpoint, POST /api/runtime/locks/analyze, accepts bounded per-thread acquire/release traces, builds a lock-order graph, and reports potential cycles. It is trace-derived: locks are not yet automatically instrumented across every backend/worker synchronization primitive, and a cycle is a potential deadlock rather than proof of a realized deadlock.

## 5. Multi-Agent

Existing implementation reused:
- Reviewer and Tester role-specific execution.
- Parallel consultation only when deployment-owned runtime URLs and model fingerprints prove separation.
- Structured findings with evidence references.
- Cross-role conflict/corroboration analysis.
- Developer arbitration with evidence validation.
- Automatic follow-up actions are blocked when findings are not fully arbitrated with evidence.
- Post-change Reviewer/Tester review is read-only.
- Run-level and task-level role-state projections are committed atomically; task/run ownership is checked against the authoritative project records before persistence.

Independent runtime execution still depends on deployment configuration. Shared-runtime sequential passes are not represented as independent reasoning. Configured Reviewer/Tester routes are rejected when they resolve to the shared primary runtime, including routes supplied through persisted request metadata. Arbitration validation reports evidence-grounding, invalid-verdict, and deferral metrics; the metrics are persisted with role output and surfaced in the unified trace. GET /api/evaluation/agent-arbitration runs seven deterministic fixtures covering grounded completion, fabricated evidence, missing/deferred verdicts, duplicate IDs, and conflict resolution; the Evaluation Harness UI exposes the fixture report and longitudinal metrics. GET /api/evaluation/agent-arbitration/history aggregates up to 2,000 persisted Developer arbitration outputs, reporting evidence-grounding, decision coverage, deferral, and invalid-verdict rates without exposing raw run content. POST /api/evaluation/agent-arbitration/labels now records a human expected decision against the actual decision extracted from a completed persisted run, and transactionally appends the adjudication to the Cross-System Ledger. GET /api/evaluation/agent-arbitration/quality reports latest-per-reviewer agreement and a confusion matrix. Reviewer handles are caller-asserted, so this is not authenticated reviewer identity or a calibrated model-quality score. A representative real-world label set must still be populated before reporting empirical model accuracy.

## 6. Cognitive Memory

Implemented:
- Derived working, episodic, semantic, procedural, and archival-candidate tiers.
- Persistent, rebuildable hierarchy projection in cognitive_memory_nodes.
- Explicit consolidation endpoint.
- Semantic/procedural promotion requires verified-success provenance, including distinct source and verifier runs, a safe relative artifact path, a SHA-256 digest, verifier identity, and verification timestamp.
- Artifact path validation is host-independent and rejects Windows drive/UNC syntax, backslash traversal, dot segments, alternate data stream syntax, control characters, invalid Windows filename characters, trailing dots/spaces, and reserved device names even when validation runs on Linux.
- Procedural records retain preconditions, steps, rationale, and verification.
- Semantic records retain concept, statement, context, and supporting rationale.
- Retrieval weighting prefers verified semantic/procedural memories while down-weighting archival candidates.
- Evidence/confidence-weighted exponential temporal retention scores prioritize memory without changing verification status.
- Same-category lexical Jaccard links (>= 0.82) connect similar experiences and verified semantic/procedural memories; links preserve independent source experiences and provenance.
- Cognitive Memory UI exposes hierarchy counts, relation summaries, and an explicit consolidation action.
- Verified experience promotion now validates source and verification run lineage, Reviewer/Tester identity verdict, and snapshot artifact SHA-256 provenance. An additive, idempotent migration preserves legacy experiences and supplies the verification columns needed by the API.
- Lifecycle evaluation, operator transitions, deletion, and consolidation serialize their source reads and writes with SQLite `BEGIN IMMEDIATE` transactions.
- Consolidation projects active and archived experiences, maps archived lifecycle state to the `archival_candidate` tier, and prunes only quarantined/missing derived nodes and empty hierarchy clusters; source experiences and lifecycle audit events remain intact. Archived records are visible in the hierarchy but remain excluded from retrieval. Explicit experience deletion removes the source and cascading projection while retaining lifecycle history as audit evidence, which the API now reports as retained rather than deleted.

Endpoints:
- POST /api/cognitive/memory/consolidate
- GET /api/cognitive/memory/hierarchy
- POST /api/cognitive/experiences/verified

cognitive_experiences remains the source of truth. The hierarchy and relation tables are rebuildable projections. Consolidation uses deterministic policy, exponential retention decay, and lexical Jaccard relations; it is not a learned embedding-based or reinforcement-trained memory-consolidation model.

## 7. Runtime Lock-Order Analysis

Endpoints:
- POST /api/runtime/locks/analyze
- GET /api/runtime/locks/status

The trace endpoint validates bounded per-thread acquire/release events and derives lock-order edges. Live tracking wraps the AppState pipeline, snapshot-storage, project-lifecycle, and Asset Vision QA mutexes; request-scoped task-local state follows async worker-thread migration. Live telemetry retains at most 10,000 distinct order edges and reports rejected edge attempts through `dropped_order_edge_count`; each requested acquisition contributes at most one observation attempt. Reacquiring an already-held non-reentrant lock is retained as a self-edge and reported as a potential self-deadlock cycle. The status endpoint reports observed edges and potential cycles. Unwrapped Tokio locks, OS synchronization, and background tasks outside request scopes remain uninstrumented. A directed cycle is a potential lock-order deadlock, not proof of a realized deadlock.

## 8. Unified Trace, Replay, and Event Ledger

- GET /api/projects/{id}/trace merges project audit events, cross-system ledger events, agent runs/role outputs, DAG dispatch lifecycle, asset jobs/promotions, query executions/retrieval runs, patch batches, workspace scans, snapshots, repair attempts/runs, and project-linked cognitive experiences into a bounded chronological view.
- Project Trace UI supports filtering and read-only event stepping. Explicit UI interactions are also recorded as bounded Cross-System Ledger events. It does not re-execute side effects.
- Patch, repair, scan, snapshot, and memory events explicitly declare that timeline playback is evidence-only; state-changing replay requires a new approval-gated operation.
- New audit events use SHA-256 v2 canonical JSON hashes that bind event ID, actor, project, event type, resource, predecessor hash, timestamp, and details. Verification remains backward-compatible with v1 records and reports the legacy/v2 counts.
- Deterministic command replay still requires complete input/tool-output/model fingerprints and explicit approval; the current replay control is evidence/timeline replay only.

## Validation

GitLab pipeline `3140644215` ran against commit `88ca6849`. `frontend_verify` passed. `asset_agent_verify` passed with 11 Rust tests and `cargo check`; the Linux integration test spawned a real child process and verified finite `RLIMIT_AS`, `RLIMIT_CPU`, `PR_SET_NO_NEW_PRIVS`, and a dedicated process group. `backend_verify` compiled and ran 785 tests: 779 passed, 5 failed, and 1 was ignored. The five failures were in migration fixture setup, a large-value runtime-budget threshold expectation, and path-condition/CFG expectations; follow-up commits `ca8f82cf`, `c02fc0bf`, and `1f340abd` corrected those test assumptions and the isolated-schema migration behavior. The backend release build did not run because the test stage failed.

A post-fix pipeline, `3140660821` on `1f340abd`, could not start any jobs because GitLab returned `ci_quota_exceeded`. The Windows GNU target compile check for the Job Object implementation and its tests has been added to `asset_agent_verify`, but it has not run yet due to that quota failure. Thus the Linux child-process quota behavior is verified; Windows runtime enforcement, Blender/GLB/Bevy E2E, and real-project gameplay/multiplayer acceptance still require their paired Windows workstation and game-project runs. Human arbitration labels likewise need to be populated by reviewers before empirical quality can be reported.

The paired Windows Agent must separately verify Blender interactive review and Job Object behavior; a real Game Project must supply the eight project-owned E2E tests before gameplay/multiplayer behavior can be claimed as passing.

The Windows `JobGuard` is intentionally `Send` but not `Sync`: one owner serializes termination, quota mutation, interactive preservation, and handle closure.

