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
- Syntax-derived CFG nodes and branch edges for if/else, match arms, loops, break/continue, return exits, and backedges.
- CFG labels and taint path conditions preserve source predicates and match patterns, including loop conditions and match guards.
- Match CFG models ordered pattern fallthrough and routes a failed arm guard to the next pattern test instead of treating every arm as an independent selector branch.
- Let-else CFG evaluates the initializer before the pattern branch, separates success/failure predicates, and carries the successful pattern condition through the remainder of its lexical block.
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
- Alias analysis, sanitizer modeling, macro expansion, trait dispatch, generic monomorphization, and cross-crate call resolution remain outside the model.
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

Independent runtime execution still depends on deployment configuration. Shared-runtime sequential passes are not represented as independent reasoning. Configured Reviewer/Tester routes are rejected when they resolve to the shared primary runtime, including routes supplied through persisted request metadata. Arbitration validation reports evidence-grounding, invalid-verdict, and deferral metrics; the metrics are persisted with role output and surfaced in the unified trace. GET /api/evaluation/agent-arbitration runs seven deterministic fixtures covering grounded completion, fabricated evidence, missing/deferred verdicts, duplicate IDs, and conflict resolution; the Evaluation Harness UI exposes the fixture report and longitudinal metrics. GET /api/evaluation/agent-arbitration/history aggregates up to 2,000 persisted Developer arbitration outputs, reporting evidence-grounding, decision coverage, deferral, and invalid-verdict rates without exposing raw run content. These are observed operational metrics, not a calibrated model-quality score. A representative labeled real-world conflict dataset remains future evaluation work.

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

Endpoints:
- POST /api/cognitive/memory/consolidate
- GET /api/cognitive/memory/hierarchy

cognitive_experiences remains the source of truth. The hierarchy and relation tables are rebuildable projections. Consolidation uses deterministic policy, exponential retention decay, and lexical Jaccard relations; it is not a learned embedding-based or reinforcement-trained memory-consolidation model.

## 7. Runtime Lock-Order Analysis

Endpoints:
- POST /api/runtime/locks/analyze
- GET /api/runtime/locks/status

The trace endpoint validates bounded per-thread acquire/release events and derives lock-order edges. Live tracking wraps the AppState pipeline, snapshot-storage, project-lifecycle, and Asset Vision QA mutexes; request-scoped task-local state follows async worker-thread migration. Live telemetry retains at most 10,000 distinct order edges and reports rejected edge attempts through `dropped_order_edge_count`; each requested acquisition contributes at most one observation attempt. Reacquiring an already-held non-reentrant lock is retained as a self-edge and reported as a potential self-deadlock cycle. The status endpoint reports observed edges and potential cycles. Unwrapped Tokio locks, OS synchronization, and background tasks outside request scopes remain uninstrumented. A directed cycle is a potential lock-order deadlock, not proof of a realized deadlock.

## 8. Unified Trace, Replay, and Event Ledger

- GET /api/projects/{id}/trace merges project audit events, agent runs, agent role outputs, DAG dispatch lifecycle, asset jobs/promotions, query executions, and retrieval runs into a bounded chronological view.
- Project Trace UI supports filtering and read-only event stepping. It does not re-execute side effects.
- New audit events use SHA-256 v2 canonical JSON hashes that bind event ID, actor, project, event type, resource, predecessor hash, timestamp, and details. Verification remains backward-compatible with v1 records and reports the legacy/v2 counts.
- Deterministic command replay still requires complete input/tool-output/model fingerprints and explicit approval; the current replay control is evidence/timeline replay only.

## Validation

At commit `aa0ec100f692ad0fd27e05a8885c75189c03ec86`, GitLab pipeline `3136580175` completed successfully: `backend_verify`, `frontend_verify`, and `asset_agent_verify` all reported success. The subsequent documentation, runtime lock-order, Multi-Agent routing, structured CFG, runtime-budget, cognitive-memory path-validation, planning-counter, and DAG-scheduler commits (`473d9fbd`, `a4f93cf3`, `580b7cb6`, `5eb60999`, `7ae6589e`, `fd5e30d6`, `9e26b364`, `ffa09081`, `f543f4f0`, `41d634b4`, `d2a1236c`, `81276278`, `31224b11`, `23854991`, `62569431`, `347433e4`, `4613c915`, `e0040e8e`, `1fb99047`, `0a3fe59b`, `1276adc2`, `b31f869f`, `b87d36ee`, `077a064b`, `819f39ac`, `e8bf38c8`, `925e7c65`, `6e1fc9d9`, `b9998e9d`, `a7959ebc`, `6c12b34c`, `143b7512`, `8e750471`, `f03f3202`, `9e289e8c`, `09ca473a`, `c59bc13c`, `95f44659`, `8e2f942b`, `be28711d`, `184fb3a4`, `2b75140a`, `49022ec5`, `5b9d6bc2`, `dce2a494`, `fd1a8779`, `d0f2ba5c`, `00eb9e66`, `101f5a13`, `13eed7cb`, `a572d04c`, `d1c86c39`, `47ff26fc`, `1c47b1b0`, `60d65554`, `25d5b9a3`, `03828a89`, `b4683d83`, `2a9ae10d`) were pushed with `[skip ci]` and have not yet been compiled or tested by CI. This is repository CI evidence for the earlier exact commit, not a substitute for deployment-specific runtime acceptance. Blender interactive review, Windows Job Object behavior, Linux worker isolation under production limits, and gameplay/multiplayer E2E still require their paired workstation/game-project acceptance runs.

The paired Windows Agent must separately verify Blender interactive review and Job Object behavior; a real Game Project must supply the eight project-owned E2E tests before gameplay/multiplayer behavior can be claimed as passing.

