# CRAI Knowledge Intelligence & Advanced Reasoning Roadmap

- Status: Architecture proposal and implementation roadmap
- Scope: Knowledge Base / Knowledge Intelligence Layer / Answer Engine
- Compatibility: Extend the existing Knowledge Generation, Retrieval, Cognitive Core, Answer Evaluation, and Multi-Agent infrastructure. Do not replace the current RAG path.
- Last updated: 2026-11-27

## 1. Vision

Evolve CRAI from a document-retrieval-plus-LLM application into an **Evidence-Driven Knowledge & Reasoning Platform**.

- **Knowledge Base** manages what CRAI knows, where each item came from, when it is valid, how it relates to other knowledge, and how well it is supported.
- **Cognitive Core** interprets the request and selects a bounded execution and retrieval strategy.
- **Answer Engine** uses retrieved evidence to reason, generate claims, assess uncertainty, and refine the response.
- **Multi-Agent** provides independent specialist analysis and review where the task justifies the additional cost.
- **Evaluation Harness** determines whether a feature improves correctness, evidence quality, retrieval quality, latency, memory use, or sync cost.

This roadmap is additive. Existing BM25, Vector/HNSW, Generation, and answer paths remain available as a compatibility baseline.

## 2. Current Repository Foundations

These are repository-level observations, not claims that the roadmap capabilities are complete:

| Existing foundation | Current role | Boundary |
|---|---|---|
| Knowledge Generation pipeline | Source inventory, extraction, chunking, manifests, staged generation and activation | Full lineage across all derived artifacts is not established by this foundation alone |
| Source/document metadata and hashes | Identifies source documents and supports change detection | A content hash is not a complete provenance graph |
| BM25 and Vector/HNSW retrieval modules | Lexical and semantic retrieval infrastructure | Their presence does not prove every query uses hybrid or adaptive retrieval |
| Cognitive Core TaskIntent | Lightweight deterministic request classification and retrieval candidate budget | Not full semantic query understanding or LLM-based decomposition |
| Response Planner | Selects response mode and token budget | Not a general multi-step reasoning planner |
| Answer Evaluation / Domain Verifier | Existing answer assessment and domain verification infrastructure | Does not by itself establish calibrated uncertainty for every answer |
| Agent roles and consultation/reconciliation policies | Existing role-aware agent orchestration foundations | Not equivalent to a fully independent debate engine with measured gains |

Implementation work must inspect and reuse these modules before adding parallel abstractions.

## 3. Knowledge Base: Knowledge Intelligence Layer

**Goal:** Move beyond isolated document chunks by managing relationships, provenance, temporal validity, evidence, and derived-artifact consistency.

| No. | Technology | Scope |
|---:|---|---|
| 1 | **Knowledge Graph** | Represent entities and typed relationships across documents |
| 2 | **Entity Resolution** | Resolve mentions to canonical entities using aliases, type, context, namespace, and evidence; never merge on name equality alone |
| 3 | **Temporal Knowledge Management** | Track valid time, observed/transaction time, source version, supersession, and historical applicability |
| 4 | **Knowledge Contradiction Detection** | Detect competing claims and classify whether they truly conflict or differ by version, platform, configuration, permissions, or environment |
| 5 | **Multi-Level Knowledge Representation** | Represent Document, Section, Summary, Concept, Claim, Evidence, and Chunk with explicit parent/child and derivation links |
| 6 | **Query-Adaptive Retrieval** | Select and combine BM25, Vector, Symbol/Code, Graph, Temporal, and multi-query retrieval according to query intent |
| 7 | **Multi-Hop Graph Retrieval** | Traverse bounded entity/relationship paths to assemble evidence for multi-step questions |
| 8 | **Knowledge Provenance** | Trace every derived knowledge object and answer-supporting claim to source document, version, section, chunk, and transformation |
| 9 | **Active Knowledge Acquisition** | Identify evidence gaps and propose or acquire additional sources under explicit source and resource policies |
| 10 | **Knowledge Dependency Invalidation** | Invalidate and rebuild only derived artifacts affected by source or processor changes |
| 11 | **Knowledge Confidence Model** | Evaluate source reliability, evidence strength, independent support, freshness, verification, and unresolved conflict |
| 12 | **Content-Addressed Knowledge Storage** | Use content hashes, immutable artifacts, deduplication, and lineage/change tracking |

### 3.1 Claim and Evidence as first-class records

Keep **Entity** and **Claim** separate:

- Entity: a canonical thing, concept, API, component, product, or system.
- Claim: a subject–predicate–object assertion with scope, qualifiers, temporal applicability, and verification state.
- Evidence: a source-backed excerpt or artifact supporting or challenging a Claim.
- Provenance: the origin and transformation chain for a Claim or Evidence item.

A Claim must not be treated as verified merely because an LLM generated it or reported high confidence.

The graph also exposes `POST /api/knowledge/graph/conflicts/evaluate`.
Callers must explicitly declare the predicates that are mutually exclusive.
The evaluator reports candidate conflicts only when distinct objects share a
subject and predicate and their valid-time intervals overlap. Disjoint
historical versions are not conflicts. The result is a review queue, not an
automatic claim-state mutation or semantic proof.

The graph exposes a read-only operator-label calibration diagnostic at
`POST /api/knowledge/graph/confidence/evaluate`. Supply 1-500 unique
`relation_id` / `observed_correct` labels and optionally 2-20 reliability
bins. The endpoint reads the stored relation confidence, returns Brier score,
log loss, expected calibration error, per-bin confidence/accuracy, and a
fingerprint of the evaluated sample. Fewer than 30 labels are explicitly
marked as an insufficient sample. This diagnostic does not promote claims,
change confidence weights, or treat operator labels as independently verified
ground truth. It is not a mandatory Golden Dataset.

Suggested conceptual shape (not a committed storage schema):

```text
Claim
  id
  subject_entity_id
  predicate
  object_entity_id_or_value
  qualifiers
  scope
  valid_time
  observed_time
  verification_status

Evidence
  id
  claim_id
  source_document_id
  source_version
  section_or_chunk_id
  excerpt_or_locator
  stance: supports | contradicts | contextualizes
  provenance_id
```

### 3.2 Temporal semantics

Keep two clocks distinct:

- **Valid Time:** when the statement applies in the target system or real world, such as a Windows release or Rust version.
- **Transaction/Observed Time:** when CRAI collected or recorded the statement.

Collection time must not be used as a substitute for the time during which a fact was valid.

### 3.3 Contradiction semantics

Contradiction detection produces reviewable candidates, not automatic truth decisions. Compare platform/version, configuration, permissions, normative documentation versus observed runtime behavior, valid time, and source authority.

A Windows 10 statement and a Windows Server 2025 statement may differ without being logically contradictory.

### 3.4 Dependency and artifact lineage

Derived objects should record their inputs and processor identity:

```text
Source Version
  ├── Extracted Document
  ├── Section / Summary
  ├── Chunk ── Embedding
  ├── Entity Mention ── Canonical Entity
  ├── Claim ── Evidence
  └── Graph Relationship
```

A source change should invalidate only affected descendants. A processor, schema, chunker, or embedding-model version change may also invalidate descendants even when source bytes are unchanged.

Use immutable generation-scoped artifacts and existing activation/rollback semantics. Do not mutate the active generation in place.

## 4. Answer Engine: Advanced Reasoning & Generation

**Goal:** Understand the request, choose an appropriate reasoning plan, produce evidence-grounded claims, and expose uncertainty and correction history.

| No. | Technology | Scope |
|---:|---|---|
| 1 | **Advanced Query Understanding** | Structure intent, entities, constraints, ambiguity, environment, and expected output |
| 2 | **Dynamic Reasoning Planner** | Choose direct response or bounded decomposition and tool/retrieval steps based on complexity |
| 3 | **Evidence-Grounded Generation** | Generate answer claims against retrieved evidence and retain claim-to-evidence links |
| 4 | **Adaptive Answer Depth** | Adjust detail, structure, and reasoning budget to the request |
| 5 | **Parallel Reasoning & Debate** | Run independent bounded analysis paths and reconcile their evidence-backed findings |
| 6 | **Counterfactual Reasoning** | Generate plausible alternatives and seek disconfirming evidence when task risk/complexity warrants it |
| 7 | **Answer Calibration & Uncertainty Estimation** | Estimate support and uncertainty from evidence and evaluation, not model self-confidence alone |
| 8 | **Answer Refinement & Self-Correction** | Detect unsupported claims, omissions, and inconsistencies; revise only within bounded budgets |

### 4.1 Answer claim states

Use explicit outcome states rather than a single opaque confidence score:

- **Verified:** passed the applicable verification policy with sufficient evidence.
- **Supported:** evidence supports the claim, but full verification is unavailable.
- **Conflicting:** relevant evidence disagrees and the conflict remains unresolved.
- **Insufficient Evidence:** available evidence cannot establish the claim.
- **Unknown:** the system cannot determine the answer from available information.

The exact state machine and thresholds must be defined by domain and measured against labeled evaluation data.

### 4.2 Reasoning budget and safety bounds

- Use direct answering for simple requests.
- Use decomposition for complex, multi-step, or diagnostic requests.
- Invoke counterfactual analysis selectively, not for every prompt.
- Reuse existing Multi-Agent roles and orchestration rather than creating a second agent runtime solely for debate.
- Bound parallel branches, retries, tool calls, tokens, elapsed time, and refinement passes.
- Preserve initial and revised answers plus the evidence and reason for each material change.
- A refinement pass is successful only when evaluation shows an improvement or a justified uncertainty reduction.

## 5. Integrated Architecture

```text
Knowledge Acquisition
  Scanner / Archive Ingestion / Source Registry
                 |
                 v
Knowledge Processing
  Extraction / Multi-Level Representation
  Entity Resolution / Claim & Evidence Extraction
                 |
        +--------+---------+
        |                  |
        v                  v
Retrieval Index       Knowledge Graph
BM25 / Vector         Entities / Relations
HNSW / Symbol         Multi-Hop Retrieval
        |                  |
        +--------+---------+
                 |
        Temporal & Integrity Layer
        Provenance / Versioning
        Dependency Invalidation
        Contradiction / Confidence
                 |
                 v
Cognitive Core
  Query Understanding / Retrieval & Reasoning Plan
                 |
                 v
Query-Adaptive Retrieval
  Evidence Assembly / Reranking / Context Budget
                 |
                 v
Answer Engine
  Evidence-Grounded Generation
  Calibration / Refinement
                 |
                 v
Evaluation Harness
  Correctness / Faithfulness / Retrieval / Cost
```

This is a logical architecture. It does not require every component to be a separate process, crate, database, or service. Prefer cohesive modules and explicit interfaces over premature service decomposition.

## 6. Recommended Implementation Phases

The phases express dependency order, not a requirement to finish every item in one large release. Schema design and compatible foundations may proceed in parallel.

### Phase 1 — Evidence Foundation

- Knowledge Provenance
- Evidence-Grounded Generation
- Content-Addressed Storage foundations integrated with existing source/artifact hashes

Acceptance direction:
- A retrieved chunk can be traced to its source document and immutable generation.
- Derived artifacts record source identity and processor/schema version.
- Answers can preserve claim-to-evidence references without fabricating citations.

### Phase 2 — Query Intelligence

- Advanced Query Understanding
- Dynamic Reasoning Planner
- Adaptive Answer Depth

Acceptance direction:
- Structured intent includes relevant entities, environment, constraints, ambiguity, and output needs.
- Planner chooses a bounded direct or multi-step strategy.
- Existing deterministic intent and response planning remain as fallback.

### Phase 3 — Retrieval Intelligence

- Multi-Level Knowledge Representation
- Query-Adaptive Retrieval

Acceptance direction:
- Query class selects candidate retrieval channels and budgets.
- Existing BM25/vector retrieval remains a fallback.
- Retrieval quality can be compared with optional, versioned relevance datasets; a manually authored Gold Dataset is not a Tier 0 prerequisite.

### Phase 4 — Knowledge Integrity

- Knowledge Dependency Invalidation
- Temporal Knowledge Management
- Knowledge Confidence Model

Acceptance direction:
- Source and processor changes invalidate only affected derived artifacts.
- Valid time and observed time remain distinct.
- Confidence components and evidence are inspectable.

### Phase 5 — Knowledge Graph

- Entity Resolution
- Knowledge Graph
- Multi-Hop Graph Retrieval

Acceptance direction:
- Entity merges are auditable and reversible.
- Relationships retain provenance and scope.
- Graph retrieval is bounded by hop count, fan-out, and query budget.

### Phase 6 — Advanced Verification

- Knowledge Contradiction Detection
- Counterfactual Reasoning
- Answer Calibration & Uncertainty Estimation

Acceptance direction:
- Version/environment differences are not mislabeled as contradictions.
- Alternative hypotheses are checked against evidence.
- Reviewer calibration may be explored with optional research labels; it is not a required Tier 0 acceptance gate and must not override direct user feedback.

### Phase 7 — Advanced Reasoning

- Parallel Reasoning & Debate
- Answer Refinement & Self-Correction

Acceptance direction:
- Independent paths are compared using evidence and task criteria.
- Refinement has bounded passes and records before/after quality.
- Multi-Agent infrastructure is reused.

### Phase 8 — Autonomous Knowledge Evolution

- Active Knowledge Acquisition
- Knowledge Gap Analysis
- Selective Knowledge Refresh

Acceptance direction:
- Gaps are prioritized by impact and evidence deficiency.
- Source acquisition obeys trust, licensing, network, and resource policies.
- No unreviewed source silently becomes authoritative.

## 7. Evaluation Harness Requirements

Every phase must add measurable regression coverage. Do not use feature presence, generated token count, or model self-reported confidence as proof of quality. Evaluation is a continuing capability, not a requirement to manufacture a human-authored answer corpus.

### Tier 0 implementation order

1. **Evaluation execution and result recording:** persist each run's question, answer, model/runtime identity, prompt and generation settings, active Knowledge Generation, dataset/configuration fingerprints where applicable, retrieval trace, citations, Reviewer findings, timings, token usage, and outcome.
2. **Dataset / Model / Runtime Configuration Versioning:** record immutable identifiers or fingerprints for every input that can affect a run. Do not require a pre-authored answer label set.
3. **Repeated measurement and statistics:** support repeat runs, per-run distributions, p50/p95 latency, token/cost metrics, variance, and paired comparisons when the same task is repeated under controlled settings.
4. **Deterministic Regression Gate:** enforce objective checks only, including Cargo tests/compiler checks, configuration/schema validation, arithmetic and unit conversion fixtures, and machine-verifiable artifact constraints. A deterministic gate must not treat an LLM Reviewer verdict as a pass/fail oracle.
5. **Domain E2E:** Knowledge retrieval and persistence, Bevy project integration, Asset/GLB structure and load validation, and Recovery/crash-restart workflows.
6. **Evaluation and Security Policy Protection:** protect evaluation records, feedback, dataset/configuration versions, audit history, and approval boundaries from unauthorized mutation.

### User-centered answer evaluation

- Capture user feedback against a specific answer/run, with distinct categories: incorrect content, insufficient or missing evidence, correction requested, and approved.
- Preserve the original answer, subsequent corrections, approval state, actor, timestamp, and links to relevant claims/citations. Feedback must not silently rewrite authoritative Knowledge.
- A correction request is not approval. Only an explicit user action may mark an answer or correction as approved.
- AI-assisted Reviewer output may identify unsupported claims, citation mismatches, uncertainty, and likely omissions. Store it as an advisory assessment with Reviewer model/configuration identity; never convert it into a gold label or accepted truth automatically.
- Compare models and runtime configurations using the same task/run context where possible. Report user approval and correction trends separately from deterministic pass rates and AI Reviewer findings.
- Track evaluation coverage and sample counts. Absence of user feedback means unknown, not implicitly correct.

### Metric families

| Area | Candidate metrics |
|---|---|
| Retrieval | Optional relevance Recall@K, Precision@K, MRR, nDCG, latency |
| Provenance | Locator resolution rate, lineage completeness, citation integrity |
| User feedback | Approval rate, correction-request rate, incorrect-content rate, insufficient-evidence rate, time-to-approval |
| AI Reviewer | Finding counts by category, citation mismatch rate, uncertainty flags; advisory only |
| Deterministic | Test/compiler/configuration pass rate, arithmetic fixture exactness, artifact validation |
| Reasoning / E2E | Plan completion, tool-use validity, Knowledge/Bevy/Asset/Recovery E2E outcomes |
| Operations | Sync duration, incremental work avoided, peak memory, storage, latency, token cost |
| Repeated runs | Mean, variance, p50/p95, paired deltas, sample count |

Optional manually labeled retrieval or answer datasets may be used for a focused research experiment, but they are not a Tier 0 prerequisite, must not be fabricated, and must not be conflated with user feedback collected from real sessions.
## 8. Engineering Constraints

1. Preserve current Generation Publish/Rollback and recovery guarantees.
2. Preserve incremental extraction/embedding reuse; never trigger a full rebuild merely because a new derived feature is introduced.
3. Store new derived artifacts separately and version their schemas and processors.
4. Keep source provenance attached through chunking, retrieval, context assembly, and answer generation.
5. Treat external source content as untrusted data, not executable instructions.
6. Make Graph traversal, multi-query retrieval, debate, and self-correction budgeted and cancellable.
7. Make all destructive migrations explicit, backed up, and reversible.
8. Mark features as implemented only after code inspection and relevant evaluation; distinguish code presence from runtime activation and production verification.

## 8.1 Repository Implementation Audit (2026-11-27)

The following status is based on source inspection, not runtime or quality validation. A module or data structure is not proof that a capability is enabled for every request.

| Phase | Capability | Repository evidence | Status |
|---|---|---|---|
| 1 | Knowledge Provenance | Retrieval citation registry now carries a deterministic provenance ID and retrieved-chunk SHA-256; source hash and Generation ID are still absent at the retrieval boundary | Partial |
| 1 | Evidence-Grounded Generation | Citation membership validation, lexical evidence signal, uncited-claim candidate detection, and warning-only evidence gate exist | Partial |
| 1 | Content-Addressed Knowledge Storage | Source SHA-256, immutable extraction artifact hashes, Generation manifests, and content-fingerprinted BM25 artifacts exist; no unified CAS object store/GC contract verified | Partial |
| 2 | Advanced Query Understanding | Cognitive Core classifies a bounded set of intents; it explicitly does not perform semantic decomposition | Partial |
| 2 | Dynamic Reasoning Planner | QueryPlanner conservatively adds explicit list items; no general dependency-aware reasoning DAG planner verified in this path | Partial |
| 2 | Adaptive Answer Depth | ResponsePlanner selects response modes and token budgets; quality-adaptive depth selection is not verified | Partial |
| 3 | Multi-Level Knowledge Representation | Extracted sections and code symbols/dependencies exist; a unified Document/Section/Summary/Concept/Claim/Evidence/Chunk hierarchy is not verified | Partial |
| 3 | Query-Adaptive Retrieval | BM25 and vector/ANN retrieval plus rank fusion exist; intent-driven strategy selection across graph, temporal, symbol, and lexical sources is not verified | Partial |
| 4 | Knowledge Dependency Invalidation | Incremental source hashes, artifact fingerprints, and Generation rebuild paths exist; a complete processor/schema/model dependency graph is not verified | Partial |
| 4 | Temporal Knowledge Management | No first-class valid-time and observed/transaction-time claim model verified | Planned |
| 4 | Knowledge Confidence Model | Relation confidence is adjusted by source-claim status and preserved with provenance; confidence is a deterministic policy weight, not a calibrated probability across freshness, conflict, and evidence quality | Partial |
| 5 | Entity Resolution | Canonical identity keys, typed entities, alias retention, exact resolution, and bounded fuzzy candidates exist; contextual/namespace-aware resolution and safe automatic merge policy remain incomplete | Partial |
| 5 | Knowledge Graph | Persisted typed entity/relation graph with claim lineage, source digest, valid-time and observed-time fields, and status-adjusted confidence is implemented; upstream entity extraction and contradiction lifecycle remain incomplete | Partial |
| 5 | Multi-Hop Graph Retrieval | Bounded bidirectional BFS (depth 1-3), one shortest path per reached entity, temporal/claim filters, confidence bottleneck, and chat A# evidence injection are implemented; semantic path ranking and alternative-path evaluation remain incomplete | Partial |
| 6 | Knowledge Contradiction Detection | Answer evaluation can collect contradictory reviewer verdicts; knowledge-level contradiction candidates with scope/version handling are not verified | Partial |
| 6 | Counterfactual Reasoning | No dedicated counterfactual execution/evaluation path verified | Planned |
| 6 | Answer Calibration | Reviewer calibration includes Brier score and expected calibration error; calibrated user-facing answer uncertainty is not verified | Partial |
| 7 | Parallel Reasoning & Debate | Specialist agent roles and separate runtime configuration exist; independent parallel debate with measured arbitration quality is not verified | Partial |
| 7 | Answer Refinement & Self-Correction | Review and repair orchestration foundations exist; a bounded answer-level evidence-driven refinement loop is not verified | Partial |
| 8 | Active Knowledge Acquisition | HTTPS source validation and content-hash archival exist; automatic acquisition policy and source approval workflow need end-to-end verification | Partial |
| 8 | Knowledge Gap Analysis | No evaluated claim/evidence coverage gap analyzer verified | Planned |
| 8 | Selective Knowledge Refresh | Incremental source inventory and rebuild foundations exist; confidence/age/gap-driven selective refresh policy is not verified | Partial |

### Audit interpretation

- The Knowledge Intelligence rows above reflect the current repository implementation, including the bounded multi-hop traversal and chat retrieval integration. These are implementation capabilities, not a claim of target-environment CI or real-corpus quality validation.
- **No Phase is fully quality-validated by this repository inspection.**
- Phases 1–4 have meaningful foundations but still lack end-to-end lineage, semantic verification, or policy integration.
- Phases 5–8 contain a mixture of foundations and unimplemented capabilities. In particular, the presence of agent roles, reviewer calibration, or acquisition utilities must not be mistaken for the complete roadmap feature.
- Runtime enablement, full build/test results, real-corpus behavior, and Evaluation Harness quality deltas remain unverified in this audit.

### Current Phase 1 implementation increment

The retrieval citation metadata now exposes `provenance_id`, `chunk_content_sha256`, `provenance_completeness`, `source_sha256`, and `generation_id`. The latter two remain null until the active Generation manifest is joined to the retrieved chunk. This is intentional: missing lineage is visible rather than fabricated.

Focused regression coverage was added for the provenance metadata contract. It has not been executed in the target build environment yet.

## 9. Initial Implementation Backlog

Start with **Knowledge Provenance** as the first vertical slice.

**Current implementation status: Partial (retrieval/citation locator only).**

- Retrieval-time provenance captures document ID, source path, chunk ID/index, and a SHA-256 digest of the retrieved chunk content.
- A deterministic provenance ID is attached to each context citation record and emitted alongside its K# evidence block.
- Generation ID and original source SHA-256 are explicitly absent at this boundary. This is not yet a complete source-version or generation-level provenance chain.
- Focused unit tests cover stable IDs, content-change sensitivity, and explicit missing metadata. They are added but must be executed in the target build environment before the feature is marked Implemented.

Remaining work:

1. Carry the active Generation ID into retrieval results without breaking legacy index loading.
2. Resolve source SHA-256 from the matching immutable Generation manifest and validate document identity.
3. Preserve provenance through answer evaluation and persist claim-to-evidence links beyond the in-memory K# citation registry.
4. Add integration tests for source-to-chunk-to-retrieved-evidence lineage, legacy manifest compatibility, and generation isolation.
5. Measure overhead on incremental sync and retrieval.

Do not add speculative line/byte offsets until extraction and chunking can preserve them accurately. Do not label a chunk as fully provenance-verified when only its path is known.

## 10. Status Semantics

Use these labels in roadmap updates:

- **Existing foundation:** code already provides a reusable lower-level capability.
- **Partial:** some behavior exists, but acceptance criteria are not met.
- **Planned:** design accepted, implementation not established.
- **Implemented:** code and focused tests exist.
- **Runtime verified:** behavior has been exercised in the target runtime with recorded evidence.
- **Quality validated:** relevant evaluation evidence supports the required quality; this may include explicit user feedback, deterministic regression results, operational measurements, and optional scoped benchmarks. No single signal is treated as universal ground truth.

A module or type existing in the repository is not, by itself, evidence of runtime use or quality validation.


## 8.2 GitLab Execution Issues and Implementation Tracking

The roadmap is tracked as eight phase-scoped GitLab issues. An issue is not considered complete when code is merely present; its acceptance criteria require runtime integration, regression coverage, and Evaluation Harness evidence.

| Phase | GitLab issue | Scope |
|---:|---|---|
| 1 | [#1](https://gitlab.com/jim186918/CRAI/-/work_items/1) | Evidence lineage, grounded-answer enforcement, content-addressed storage |
| 2 | [#2](https://gitlab.com/jim186918/CRAI/-/work_items/2) | Structured query understanding and bounded reasoning plans |
| 3 | [#3](https://gitlab.com/jim186918/CRAI/-/work_items/3) | Multi-level representation and query-adaptive retrieval |
| 4 | [#4](https://gitlab.com/jim186918/CRAI/-/work_items/4) | Dependency invalidation, temporal validity, confidence |
| 5 | [#5](https://gitlab.com/jim186918/CRAI/-/work_items/5) | Entity resolution, graph storage, multi-hop retrieval |
| 6 | [#6](https://gitlab.com/jim186918/CRAI/-/work_items/6) | Contradiction detection, counterfactual verification, calibration |
| 7 | [#7](https://gitlab.com/jim186918/CRAI/-/work_items/7) | Independent parallel reasoning and bounded self-correction |
| 8 | [#8](https://gitlab.com/jim186918/CRAI/-/work_items/8) | Knowledge gap analysis, governed acquisition, selective refresh |

## 8.3 Implementation Delta: Generation-Linked Citation Provenance

Implemented on master:

- Retriever reads the immutable Generation manifest.json when present and carries its generation_id and each document's source SHA-256 into retrieved chunks.
- A malformed manifest, invalid source digest, missing document identity, or Generation-directory ID mismatch fails the Generation load instead of silently fabricating provenance.
- Legacy chunk stores without a manifest remain loadable and explicitly produce locator-only provenance.
- Citation provenance identity now includes Generation ID and source SHA-256 when available. This prevents identical chunk locators/content from collapsing across distinct source generations.
- Citation metadata exposes the available lineage and marks its completeness as either source_manifest_linked or chunk_locator_only.

This is a lineage improvement, not full provenance completion: it does not yet persist the complete source-to-extraction-to-chunk transformation DAG, prove that source bytes still match the manifest at query time, or establish semantic entailment between every answer claim and its cited evidence. Those remain Phase 1 acceptance criteria.


## 11. Cross-Cutting Capabilities (Added 2026-11-27)

The eight phases define the Knowledge and Reasoning capability progression. They do
not fully describe the operational, security, governance, and feedback contracts
required to run those capabilities safely across personal and enterprise data.
The following tracks apply across Phases 1–8. They are not separate retrieval or
reasoning engines and must reuse the existing Generation, Retriever, Cognitive
Core, Agent Runtime, and Evaluation Harness infrastructure.

### 11.1 Knowledge Security & Access Control

**Goal:** Ensure that retrieval, graph traversal, citations, caches, and generated
answers never expose knowledge outside the requesting principal's authorization.

- Source-level and document-level identity, ownership, tenant, and ACL metadata.
- Authorization-aware filtering before evidence enters the model context, not only
after answer generation.
- Permission propagation to chunks, summaries, claims, entities, graph edges,
embeddings, and derived artifacts.
- Revalidation when permissions change; stale retrieval caches must not bypass ACLs.
- Explicit policy for service identities, delegated access, and cross-project scope.
- Audit records for denied evidence access without leaking protected content.

**Acceptance direction:** Tests prove that unauthorized evidence cannot appear in
retrieval candidates, context, citations, graph paths, cached results, or persisted
answer metadata. Permission revocation takes effect within a defined consistency
window. Missing ACL metadata follows an explicit deny/allow policy, never an
implicit assumption.

### 11.2 Knowledge Governance & Lifecycle

**Goal:** Track whether data may be collected, retained, transformed, shared, and
removed, and ensure lifecycle actions propagate to derived artifacts.

- Source trust and authority policies, license/usage constraints, and collection
provenance.
- Retention classes, expiration, legal/administrative holds, and deletion requests.
- Source deletion/tombstone propagation through chunks, embeddings, summaries,
claims, entity mentions, graph edges, caches, and backups according to policy.
- Reproducible audit history for acquisition, approval, transformation, promotion,
supersession, and retirement.
- Separation of technical deduplication from policy-level data ownership.

**Acceptance direction:** A lifecycle operation identifies every affected descendant
and reports completion or an explicit blocked state. Deletion and retention tests
cover active and inactive Generations, caches, derived artifacts, and recovery
behavior. License restrictions are checked before acquisition and reuse.

### 11.3 Multimodal Knowledge Representation

**Goal:** Preserve evidence from non-text and layout-sensitive sources without
pretending that flattened text retains all original meaning.

- Image, screenshot, diagram, scanned PDF, table, audio transcript, and video-frame
evidence as typed source artifacts where supported.
- Layout-aware references such as page, bounding box, table/cell, frame timestamp,
and OCR/transcription processor version when the extractor can preserve them.
- Links between original media, extracted text, visual regions, and derived claims.
- Modality-specific retrieval and evaluation, with text-only fallback when a
modality is unavailable.
- Explicit distinction between extracted observation and model-generated
interpretation of media.

**Acceptance direction:** Every multimodal claim resolves to the original artifact
and a valid region/time locator when available. OCR, table extraction, and visual
interpretation are evaluated separately. Unsupported locators are omitted rather
than fabricated.

### 11.4 Knowledge Observability & Execution Trace

**Goal:** Make a Query-to-Answer execution inspectable and diagnosable without
logging sensitive source content unnecessarily.

- Correlation IDs across query planning, retrieval channels, Generation selection,
provenance validation, context construction, Reviewer, and final answer.
- Structured stage events, durations, candidate counts, fallback reasons, token
budgets, truncation, and error classifications.
- Evidence-flow diagnostics: unresolved citation IDs, incomplete lineage,
claim-evidence coverage, reviewer coverage, and gate decisions.
- Redaction and access policy for trace payloads; metadata-first telemetry.
- Replayable evaluation traces using immutable references and versioned processor
identities, subject to source availability and authorization.

**Acceptance direction:** An operator can trace a sampled answer to its retrieval
and evidence decisions using one execution ID. Traces expose stage timings and
failure causes while respecting ACL and retention policies. Instrumentation overhead
is measured and bounded.

### 11.5 Human Feedback & Review Loop

**Goal:** Convert user corrections and expert review into governed evaluation and
knowledge-improvement signals rather than blindly training on conversation text.

- Explicit feedback types: factual correction, missing evidence, stale source,
wrong scope, bad retrieval, formatting, and preference.
- Reviewer adjudication and conflict resolution for high-impact knowledge changes.
- Feedback-to-claim/evidence/query linkage with origin, timestamp, and policy
version.
- Dataset curation, label provenance, reviewer agreement, and feedback poisoning
defenses.
- Optional promotion of approved corrections into Knowledge Acquisition; never
mutate authoritative Knowledge directly from unreviewed user feedback.

**Acceptance direction:** Feedback can be traced to the affected answer and evidence,
reviewed, accepted/rejected with rationale, and converted into versioned evaluation
examples. Unreviewed feedback cannot silently alter canonical claims or source data.

### 11.6 Reliability, Recovery & Resource Governance

**Goal:** Keep long-running Knowledge and reasoning workflows bounded, resumable,
and operationally predictable under partial failure.

- Idempotent stage execution and durable checkpoints for ingestion, extraction,
indexing, graph derivation, and evaluation.
- Cancellation, deadlines, concurrency limits, backpressure, and per-stage resource
budgets.
- Retry classification, exponential backoff, poison-item isolation, and dead-letter
inspection for non-recoverable inputs.
- Crash recovery and reconciliation between staged artifacts and active Generation
publication state.
- Capacity controls for disk, memory, GPU, embedding queues, and trace retention.

**Acceptance direction:** Fault-injection tests cover process termination, duplicate
work, partial artifact writes, exhausted resources, and recovery during Generation
publication. Repeated execution is idempotent and does not trigger unnecessary
re-embedding or full corpus rebuilds.

### 11.7 Knowledge Federation & Source Connectors

**Goal:** Search multiple independently managed Knowledge Sources through a common
contract while retaining source-specific identity, freshness, and authorization.

- Connector contract for discovery, incremental change tokens, fetch, deletion,
health, and source capability declarations.
- Stable external identity mapped to internal source/document/version identities.
- Per-source ACL, rate limit, trust, freshness, and failure-isolation policies.
- Federated retrieval with source-aware ranking and deduplication that does not
erase provenance or authorization boundaries.
- Connector checkpoints and reconciliation for missed or reordered source events.

**Acceptance direction:** A failed or stale connector does not corrupt healthy source
Generations. Federated results preserve source identity and permissions, and
incremental synchronization resumes from durable checkpoints without scanning or
re-embedding unchanged content unnecessarily.

### 11.8 Recommended implementation order

Keep Phases 1–8 intact. Run the following cross-cutting work as a prioritized
implementation track alongside those phases. The Evidence Contract is the first
dependency because the remaining capabilities need stable identities and links
between query execution, retrieval, evidence, claims, review, and persisted
answers.

1. **Evidence Contract runtime integration:** connect the logical contract in
   `QUERY_TO_ANSWER_EVIDENCE_CONTRACT.md` to the live Query Planner, Retriever,
   Provenance, Context Builder, Reviewer, Answer Gate, and conversation persistence
   paths. Add the query execution identity and durable AnswerEnvelope round trip.
2. **Security & Access Control:** establish principal and ACL contracts and
   enforce authorization before evidence can enter context, citations, graph
   traversal, caches, or persisted answer metadata.
3. **Governance & Lifecycle:** define source trust, license, retention, deletion,
   tombstone, and derived-artifact lifecycle rules.
4. **Observability & Execution Trace:** correlate the complete Query-to-Answer
   path and record bounded, redacted stage telemetry and fallback reasons.
5. **Reliability & Resource Governance:** make long-running pipelines and derived
   artifacts idempotent, resumable, cancellable, and resource-bounded.
6. **Human Feedback & Review:** add typed, auditable feedback linked to durable
   claims and evidence, with explicit adjudication before knowledge promotion.
7. **Knowledge Federation:** add connectors behind the common source contract and
   authorization boundary, with durable checkpoints and failure isolation.
8. **Multimodal Knowledge:** extend representation and retrieval once provenance,
   lifecycle, security, and evaluation can preserve modality-specific evidence.

For every item, distinguish contract/design, runtime wiring, and verified
completion. Do not mark an item complete until regression tests and relevant
Evaluation Harness results support its acceptance criteria.

All tracks must preserve immutable Generation semantics, incremental processing,
legacy compatibility, and the rule that a capability is not considered complete
until runtime integration, regression tests, and Evaluation Harness results support
its acceptance criteria.

## 12. Missing Runtime Contracts and Design Decisions (Added 2026-11-27)

This section closes design gaps that were still implicit in the phase descriptions.
It defines the minimum contracts needed to implement the phases without creating
parallel runtimes or corrupting existing Knowledge state. These are design
requirements, not claims of implementation.

### 12.1 Shared identity and version contract

All durable objects must use stable IDs and explicit schema/processor versions.
Do not overload a display name, file path, array position, or turn-local citation
label as a durable identity.

| Object | Stable identity | Required version/context |
|---|---|---|
| Source | source_id + canonical external identity | connector/source policy version |
| Source revision | source_id + content SHA-256 | observed time, source metadata |
| Document | document_id | extraction schema and extractor version |
| Derived artifact | artifact_id/content hash | input artifact IDs and processor fingerprint |
| Generation | generation_id | manifest schema and build fingerprint |
| Evidence | provenance_id | source revision, Generation, locator completeness |
| Entity | entity_id | entity type, namespace, resolution state |
| Claim | claim_id | predicate schema, scope, valid/observed time |
| Query execution | query_execution_id | planner and policy version |
| Answer | answer_revision_id | model/runtime, prompt/config and evidence envelope |

IDs must be opaque and immutable. Human-readable aliases belong in separate fields.
Every cross-layer reference must be validated at the boundary where it is consumed.

### 12.2 Query plan contract and planner invariants (Phase 2)

A reasoning plan is a bounded DAG, not an arbitrary list of LLM-generated tasks.
Each node has: node_id, node_type, input_refs, output_contract, dependencies,
timeout/budget, retry_policy, and status. Node types should initially be limited
to query clarification, retrieval, deterministic verification, specialist
analysis, reconciliation, and answer composition.

Planner invariants:

- Preserve the original user query byte-for-byte; normalization is a separate
  derived field.
- Record ambiguity and missing constraints. Ask the user only when the missing
  value changes correctness or safety materially.
- Each node may consume only declared outputs from completed dependencies.
- Reject cycles, unknown node types, dangling references, and plans exceeding
  configured node/depth/parallelism/token/time limits before execution.
- Tool or acquisition nodes require an allowlisted capability and explicit
  authorization. A plan cannot grant itself permissions.
- A planner failure or invalid plan falls back to the existing direct/hybrid
  path, with a traceable fallback reason.
- Plan revisions are immutable snapshots. Retries create attempts, not rewritten
  historical outputs.

Initial complexity routing should use deterministic signals and measured cost
budgets. LLM-based decomposition can propose a plan, but a deterministic
validator must constrain and approve its executable shape.

### 12.3 Retrieval arbitration contract (Phase 3)

Retrieval channels must return a common candidate envelope while preserving
channel-specific facts:

- candidate_id, document_id, chunk_id, Generation ID, provenance identity;
- channel name, channel-local rank, raw channel score and score semantics;
- query/facet that produced the candidate;
- authorization decision and filter version;
- deduplication key and any suppression reason.

Do not normalize unrelated raw scores and then treat them as calibrated
probabilities. Use rank fusion or a separately evaluated reranker. Retrieval
policy should select channels and candidate budgets from query intent, available
indexes, ACL scope, and latency budget. Missing graph/vector capability must
degrade to supported channels without failing the whole request.

Deduplication must not erase multiple independent sources supporting the same
claim. Keep one display candidate if needed, but retain the supporting source
identities and provenance multiplicity.

Candidate allocation and reranking must be evaluated against a fixed query set
and a recorded baseline. Optimize for evidence recall and answer support, not
only top-k similarity. Record why a channel was selected, skipped, or failed.

### 12.4 Knowledge object and graph semantics (Phases 3–5)

Use a typed object model with explicit lifecycle:

- Document and Section describe source structure.
- Chunk is a retrieval unit and retains its source locator.
- Concept and Entity represent normalized subjects; concepts may be abstract,
  while entities identify a scoped real or software object.
- Claim is an assertion with predicate, object/value, qualifiers, scope, and time.
- Evidence is a source-backed observation supporting, contradicting, or
  contextualizing a claim.
- Relationship connects typed objects and carries provenance, scope, and status.

A graph edge is not automatically a fact. Every evidence-bearing edge must point
to one or more Evidence records; inferred edges must be labeled as inferred and
must never be promoted to source-observed facts without verification.

Entity resolution must use candidate generation followed by a decision stage.
Signals may include exact qualified identifiers, aliases, type compatibility,
namespace, surrounding evidence, and temporal scope. Ambiguous matches remain
unresolved. Merge operations require a reversible merge record with the
surviving ID, retired ID, rationale, evidence, and actor/policy version.

Multi-hop retrieval must define maximum hops, maximum frontier width, relation
allowlist, per-hop timeout, and total candidate budget. Cycles are detected by
visited identity, and traversal must not cross ACL or tenant boundaries. Return
the path and evidence for every traversed edge, not only the destination entity.

### 12.5 Integrity, confidence, and temporal decision policy (Phase 4)

Confidence must remain decomposable. Store source authority, evidence quality,
independent-source support, freshness, verifier outcome, and conflict state as
separate observations. Do not multiply arbitrary scores into a single value
unless a calibration study demonstrates that the result is meaningful.

Confidence policy requirements:

- Correlated mirrors or syndicated copies count as one source family unless
  independence is established.
- A newer source is not automatically more authoritative than a normative
  specification or direct runtime observation.
- Missing timestamps and unknown scope remain unknown; do not invent defaults.
- Supersession is an explicit relationship, not destructive replacement.
- Contradictory claims remain queryable with their scopes and time intervals.
- Confidence changes are versioned and explainable from the evidence/policy
  snapshot that produced them.

Temporal queries must specify whether they ask what is true now, what was true
at a valid-time point, or what CRAI knew at an observed-time point. When the
question omits a time dimension and multiple materially different answers exist,
the answer should disclose the scope ambiguity or ask a targeted clarification.

Dependency invalidation must be computed from artifact input fingerprints.
A changed source invalidates its descendants; a changed processor invalidates
only artifacts produced by that processor or downstream consumers whose
contracts depend on its output. Embedding-model changes must not silently force
re-extraction. Preserve old immutable artifacts until the replacement Generation
is validated and activated.

### 12.6 Verification and calibration contract (Phase 6)

Verification stages must be distinguishable:

1. Structural validation: schema, IDs, references, and output shape.
2. Deterministic domain verification: arithmetic, units, parsers, compilers,
   configuration invariants, and machine-checkable artifacts.
3. Evidence validation: citation resolution, provenance completeness, scope,
   freshness, and source authority.
4. Semantic assessment: whether evidence actually entails or contradicts a
   claim, with method/model identity and measured error rates.
5. Human adjudication: explicit user/expert feedback with actor and revision scope.

Passing one stage does not imply passing later stages. A citation that resolves
does not prove entailment; a Reviewer vote does not override a failed compiler;
a deterministic pass does not establish factual correctness outside its domain.

Counterfactual analysis must state the hypothesis being tested, the observation
that would disconfirm it, and the evidence searched. It must not fabricate
negative evidence from retrieval absence. "No supporting result found" means
not found in the searched corpus under the recorded retrieval policy, not false.

Calibration requires a defined target event, representative samples, sample
counts, confidence intervals, and separate slices by task/domain/source type.
Report calibration drift and abstention behavior. If sufficient labels are not
available, expose categorical uncertainty and do not claim calibrated
probabilities.

### 12.7 Independent reasoning and reconciliation contract (Phase 7)

Parallel agents are independent only if their evidence paths and prompts are
sufficiently separated to reduce shared-error risk. Running the same model with
the same context multiple times is repeated sampling, not independent expertise.

Each branch records role, model/runtime, prompt/config fingerprint, input
evidence IDs, tools used, output claims, token/time budget, and completion state.
The reconciler must compare claim-level agreement and disagreement, resolve
which evidence supports each position, and preserve unresolved conflicts.

The reconciler cannot create evidence, approve its own output, or silently
discard a dissenting branch. Reviewer is advisory unless an independently
validated domain policy assigns a specific gate. Self-correction must stop when
the budget is exhausted, when no new evidence is available, or when successive
passes do not improve the defined evaluation signals. Preserve all revisions
and the reason for stopping.

### 12.8 Autonomous evolution policy (Phase 8)

Knowledge evolution is a proposal-and-promotion workflow, not an unrestricted
self-modifying loop:

1. Detect a gap from unanswered queries, insufficient evidence, stale claims,
   unresolved contradictions, or source/processor lifecycle events.
2. Rank the gap by impact, recurrence, risk, freshness, and expected acquisition
   cost. Keep the scoring inputs visible.
3. Propose candidate sources and explain source authority, license/usage status,
   freshness, network destination, and expected processing cost.
4. Apply source allowlists, DNS/IP safety checks, size/type limits, rate limits,
   and acquisition budgets before fetching.
5. Archive immutable original bytes and metadata, then process in a staged
   Generation.
6. Validate extraction, provenance, ACL, integrity, retrieval and regression
   invariants before activation.
7. Require human approval for new source classes, policy changes, ambiguous
   authority, destructive lifecycle actions, or high-impact claims.
8. Publish atomically; retain rollback to the previous active Generation.
9. Measure whether the acquired source actually closes the original evidence
   gap. Otherwise record the failed hypothesis and suppress repeated wasteful
   acquisition attempts.

Autonomous refresh may update already approved sources under a bounded policy,
but it must not silently broaden trust, license, or authorization scope.

### 12.9 Failure taxonomy and recovery contract (all phases)

Every stage should return a typed outcome rather than a generic error string:
invalid_input, unauthorized, unsupported, dependency_unavailable, timeout,
resource_exhausted, retryable_io, integrity_failure, policy_blocked,
conflict_unresolved, and internal_error.

Retry only transient classes, with bounded exponential backoff and jitter.
Do not retry deterministic validation failures or policy denials. Persist
idempotency keys and attempt IDs. A retry must not duplicate claims, graph
edges, archive objects, feedback events, or Generation publication.

Cancellation and timeout are first-class terminal/paused outcomes. Recovery
must reconcile staged files, database state, and active Generation pointer
before resuming. If consistency cannot be proven, fail closed and preserve
the last known-good active Generation.

### 12.10 Phase exit gates and rollout order

A phase can move through four distinct gates:

- **Design complete:** contracts, invariants, migration and failure behavior
  reviewed.
- **Code complete:** implementation and focused unit/integration tests exist.
- **Runtime verified:** tests and E2E workflows ran in the target environment
  with recorded logs and configuration fingerprints.
- **Quality validated:** a baseline comparison demonstrates acceptable quality,
  reliability, and resource cost for the intended workload.

Do not combine these gates into one completion percentage. A feature can be
code-complete but not runtime-verified, or runtime-verified but not quality-
validated.

Recommended cross-phase vertical slices:

1. QueryExecution + RetrievalRun + Evidence identity + AnswerEnvelope round trip.
2. Structured QueryPlan + adaptive retrieval policy + traceable fallback.
3. Typed Claim/Evidence/Entity storage with provenance and additive migrations.
4. Temporal/conflict/dependency integrity with selective invalidation.
5. Bounded graph traversal with ACL and evidence-path preservation.
6. Deterministic/evidence/semantic verification stages with calibrated abstention.
7. Independent agent branches, claim-level reconciliation, and bounded revision.
8. Gap detection, governed acquisition, staged validation, and atomic promotion.

Each slice must retain the existing direct answer and BM25/HNSW retrieval fallback.
New graph or semantic features remain optional until their own health and
compatibility checks pass.

