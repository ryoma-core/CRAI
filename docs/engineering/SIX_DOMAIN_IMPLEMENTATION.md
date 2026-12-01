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

Ingest requires source claim IDs and stable entity identity keys. Entity resolution currently performs exact canonical-name/alias matching and reports ambiguous matches without merging them. Graph search performs bounded lexical substring matching and expands matching entities to temporally valid, non-rejected claim-backed relations; it is not semantic retrieval. Chat retrieval additionally injects up to two currently verified Graph relations into the existing A# acquisition citation namespace, retaining source URL, source digest, claim ID, and evidence reference. Entity extraction remains an upstream responsibility; the API does not perform NER or fuzzy identity inference. Confidence factors are policy weights, not calibrated probabilities.

## 2. Query & Reasoning

Implemented:
- Deterministic intent-aware reasoning plan with bounded step dependencies.
- Plan is injected into the system context and retained in retrieval-run metadata.
- Adaptive candidate budget for the existing BM25/ANN hybrid path.
- Existing claim/evidence verification and answer evaluation remain authoritative.

The AdaptiveRetrievalProfile changes BM25/ANN candidate breadth. RetrievalRoutePlan recommends BM25/ANN/Graph/Temporal/Symbol channels from query intent and runtime capabilities, and persists recommendations and unavailable channels in retrieval-run metadata and the retrieval_completed hook event. BM25 remains the baseline; ANN is selected only when its index is usable. Graph routing now gates the bounded, claim-backed graph enrichment in acquisition context; it remains a distinct context pass rather than part of the BM25/ANN candidate trace. Temporal routing now executes the bounded Knowledge Graph query with historical valid-time intervals included; non-temporal graph requests remain restricted to currently valid relations. Symbol remains recommendation-only until a dedicated execution path is included in the authoritative retrieval trace. The reasoning plan is guidance; metadata distinguishes recommended work from steps proven to have executed.

## 3. Project Engineering

Implemented:
- Rust AST-based local variable data-flow edges.
- Heuristic taint propagation from selected request/input/environment sources to selected process, SQL, file, and network sinks.
- Structural control-flow summary for branches, matches, loops, and returns.
- Function-scoped backward slice over recorded local data dependencies from tainted sink variables; same-named variables in different functions are not merged.
- Workspace scans persist the report alongside existing semantic analysis.

Endpoint:
- GET /api/projects/{id}/program-analysis

Current limits:
- Rust only.
- Control-flow output is an AST structural summary, not a path-sensitive executable CFG.
- Taint findings are review candidates, not confirmed vulnerabilities.
- Alias analysis, sanitizer modeling, macro expansion, trait dispatch, and interprocedural propagation are not implemented; backward-slice propagation is deliberately bounded to each function.
- Backward slicing is currently taint-sink-oriented, not a general arbitrary program-slicing engine.

## 4. DAG Scheduler

Existing foundations retained:
- Resource telemetry and resource-aware parallelism policy.
- Lease-backed dispatch, fencing, retries, and recovery.
- Dependency cycle rejection during task scheduling and replanning.

Added:
- Ready-task response now reports blocked tasks, dependency-cycle state, missing dependency references, expired leases, and scheduler stall candidates.
- Cycle detection uses Kahn's topological algorithm.
- A dependency stall is not mislabeled as a runtime mutex deadlock.

The diagnostics identify dependency cycles and stalled/expired-lease conditions. The response explicitly labels the scope as dependency-graph-only and reports runtime lock-order deadlock detection as not implemented; arbitrary worker lock-order deadlocks are not detected.

## 5. Multi-Agent

Existing implementation reused:
- Reviewer and Tester role-specific execution.
- Parallel consultation only when deployment-owned runtime URLs and model fingerprints prove separation.
- Structured findings with evidence references.
- Cross-role conflict/corroboration analysis.
- Developer arbitration with evidence validation.
- Automatic follow-up actions are blocked when findings are not fully arbitrated with evidence.
- Post-change Reviewer/Tester review is read-only.

Independent runtime execution still depends on deployment configuration. Shared-runtime sequential passes are not represented as independent reasoning. Arbitration quality needs evaluation against labeled conflict cases.

## 6. Cognitive Memory

Implemented:
- Derived working, episodic, semantic, procedural, and archival-candidate tiers.
- Persistent, rebuildable hierarchy projection in cognitive_memory_nodes.
- Explicit consolidation endpoint.
- Semantic/procedural promotion requires verified-success provenance, including distinct source and verifier runs, a safe relative artifact path, a SHA-256 digest, verifier identity, and verification timestamp.
- Procedural records retain preconditions, steps, rationale, and verification.
- Semantic records retain concept, statement, context, and supporting rationale.
- Retrieval weighting prefers verified semantic/procedural memories while down-weighting archival candidates.

Endpoints:
- POST /api/cognitive/memory/consolidate
- GET /api/cognitive/memory/hierarchy

cognitive_experiences remains the source of truth. The hierarchy table is a rebuildable projection. The initial tier classifier is deterministic and conservative; it is not a learned memory-consolidation model.

## Validation

All changes in this increment were committed directly to master with [skip ci], in accordance with the repository workflow. The latest successful uploaded OCI Full Test log was generated from source commit f0a9e18b and reported Backend Cargo Check PASS, 711 backend tests passed, 1 ignored, Asset Agent QA 18 passed, Compose validation PASS, and Frontend Docker Build PASS. The later commits beginning at 725abb3d introduced retrieval routing, and commits 064bb594 and 752491cb further changed Project Engineering and temporal retrieval. Those later changes have not yet been run on OCI. No compile, unit-test, integration-test, or runtime success is claimed for the current HEAD.

After pulling the latest master on the OCI host, run ./test.sh and select Full Test (menu option 8). Validate the new endpoints with a disposable project/database before enabling them in a production workspace.
