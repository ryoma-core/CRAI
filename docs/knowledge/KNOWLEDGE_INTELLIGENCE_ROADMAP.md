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
- Retrieval quality is measured against a stable golden dataset.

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
- Calibration is measured on labeled examples.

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

Every phase must add measurable regression coverage. Do not use feature presence, generated token count, or model self-reported confidence as proof of quality.

| Area | Candidate metrics |
|---|---|
| Retrieval | Recall@K, Precision@K, MRR, nDCG, latency |
| Provenance | Source attribution accuracy, locator resolution rate, lineage completeness |
| Entity Resolution | Precision, Recall, merge error rate, unresolved mention rate |
| Graph Retrieval | Path validity, evidence recall, hop/fan-out cost |
| Contradiction | Precision, Recall, false-conflict rate |
| Answer | Correctness, faithfulness, citation/evidence support |
| Reasoning | Multi-step task accuracy, plan success, tool-use correctness |
| Calibration | Brier Score, Expected Calibration Error, selective risk/coverage |
| Self-Correction | Before/after correctness, regression rate, unnecessary-edit rate |
| Operations | Sync duration, incremental work avoided, peak memory, storage, latency, token cost |

Maintain human-labeled gold examples for claims, contradictions, and answer correctness. Keep evaluation datasets versioned and compare new behavior against a fixed baseline.

## 8. Engineering Constraints

1. Preserve current Generation Publish/Rollback and recovery guarantees.
2. Preserve incremental extraction/embedding reuse; never trigger a full rebuild merely because a new derived feature is introduced.
3. Store new derived artifacts separately and version their schemas and processors.
4. Keep source provenance attached through chunking, retrieval, context assembly, and answer generation.
5. Treat external source content as untrusted data, not executable instructions.
6. Make Graph traversal, multi-query retrieval, debate, and self-correction budgeted and cancellable.
7. Make all destructive migrations explicit, backed up, and reversible.
8. Mark features as implemented only after code inspection and relevant evaluation; distinguish code presence from runtime activation and production verification.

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
- **Quality validated:** relevant golden evaluation demonstrates the required quality.

A module or type existing in the repository is not, by itself, evidence of runtime use or quality validation.
