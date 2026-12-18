# Set Database Experience Learning Architecture

Date: 2026-12-18
Branch: `crazy-ai/runtime-core`
Status: Architecture specification. No Set Database storage format or runtime behavior is implemented by this document.

## 1. Purpose

CRAI must improve its future problem-solving by retaining verified outcomes from its own work and attaching those outcomes to the knowledge categories it already understands.

This is **experience accumulation**, not automatic model-weight training and not bulk ingestion of every document.

- The LLM remains the inference engine.
- Set Database is the durable, model-independent knowledge and experience workspace.
- Agents solve tasks and produce candidate experiences.
- Writer organizes accepted experiences into existing categories.
- Validator checks whether the outcome is supported and reusable.
- Future requests retrieve both conceptual knowledge and relevant past experience.

Changing the inference model must not require rebuilding the Set Database. Changing an embedding model may require a separate versioned vector index, but must not mutate the existing knowledge or experience records.

## 2. Core distinction: Knowledge vs Experience

### Knowledge

A relatively general statement, concept, rule, API behavior, or documented fact.

Example: Windows may deny deletion of a file while another process holds a handle without delete sharing.

### Experience

A record of a concrete task that CRAI investigated, what it observed, what it changed, and whether the result was verified.

Example: A Windows test could not remove a SQLite database file because a connection pool still owned an open handle. The pool was explicitly closed before cleanup, and the regression test then passed.

Knowledge answers "what is understood?" Experience answers "what happened when CRAI tried this, under which conditions, and what was the outcome?"

An Experience should link to one or more Knowledge Elements. It must not silently overwrite them.

## 3. Target architecture

```text
User Request
    |
    v
Intent / Task Planner
    |
    +--------------------> Knowledge & Experience Retrieval
    |                               |
    v                               v
Agent Execution <------------- Relevant Context
    |
    v
Task Result / Evidence
    |
    v
Experience Candidate
    |
    v
Validator
    |
    +---- rejected / needs-more-evidence ---> Quarantine
    |
    v
Writer
    |
    +--> Find existing Category / Element
    +--> Deduplicate and detect conflicts
    +--> Create or link Experience
    +--> Propose taxonomy change only if necessary
    |
    v
Permission / Approval Policy
    |
    v
Set Database Commit
    |
    v
Future Retrieval and Reuse
```

The learning loop is therefore: retrieve -> act -> observe -> validate -> organize -> persist -> reuse.

## 4. Experience lifecycle

Every candidate moves through explicit states:

1. `Captured`: task completion produced a candidate record.
2. `Normalized`: problem, environment, actions, evidence, and outcome are structured.
3. `Validated`: evidence supports the stated outcome at a recorded confidence level.
4. `Accepted`: eligible for durable storage and normal retrieval.
5. `Superseded`: a newer record replaces its recommendation for a defined scope; the old record remains auditable.
6. `Rejected`: contradicted, unsupported, unsafe, or not reproducible.
7. `Quarantined`: potentially useful but incomplete, sensitive, or awaiting review.

A successful agent response is not automatically a successful Experience. A generated answer, an attempted command, and a verified fix are different evidence levels.

### Verification levels

- `Observed`: an output, log, or state change was observed.
- `Reproduced`: the same result was reproduced under recorded conditions.
- `RegressionVerified`: a regression test or repeatable acceptance check passed.
- `ExternallyCorroborated`: an authoritative source or independent evidence supports the conclusion.
- `Unverified`: no sufficient verification exists.

Retrieval and recommendation policies must consider this level. An unverified candidate must never outrank a verified fix merely because it is newer or semantically similar.

## 5. Experience record

The logical record should contain at least:

| Field | Purpose |
|---|---|
| experience_id | Stable immutable identity |
| task_id / execution_id | Link to the originating execution |
| problem_statement | Normalized symptom and goal |
| environment | OS, runtime, product/version, configuration, relevant constraints |
| category_ids | Existing taxonomy locations |
| knowledge_element_ids | Concepts this experience supports or qualifies |
| observations | Logs, errors, measurements, state observations |
| actions | Ordered actions taken, with sensitive values redacted |
| outcome | Success, partial success, failure, or inconclusive |
| verification_level | Evidence strength |
| evidence_refs | Content-addressed evidence/provenance references |
| applicability | Conditions and scope in which the result applies |
| limitations | Known cases where it may not apply |
| confidence | Calibrated confidence, not free-form certainty |
| created_at / updated_at | Audit timestamps |
| status | Lifecycle state |
| supersedes / conflicts_with | Explicit lineage and conflict edges |
| writer_version / schema_version | Reproducibility and migration support |

The record must not store secrets, credentials, access tokens, or unrestricted raw user data. Evidence should be referenced through controlled objects with redaction and access policy.

## 6. Writer behavior

Writer is an organizer and curator, not an unconstrained database agent.

For each validated candidate it should:

1. Extract a concise problem signature and environment scope.
2. Search existing categories and Elements using metadata, BM25, and vector retrieval.
3. Compare candidate meaning and applicability with existing records.
4. Choose one of four outcomes:
   - attach as a new Experience under an existing category;
   - add a new Knowledge Element and link the Experience as evidence;
   - add a qualification/exception to an existing Element without erasing its history;
   - propose a new Category when the current taxonomy genuinely cannot represent it.
5. Detect duplicates, contradictions, version differences, and environment-specific behavior.
6. Preserve source provenance and the original execution reference.
7. Submit a bounded write intent to the permission/approval layer.
8. Commit only the authorized payload and record the commit result.

Writer must not create a new Category for every incident. It should prefer reuse of the existing taxonomy and create new branches only when justified by repeated evidence or a clear conceptual distinction.

## 7. Retrieval behavior

A future task should retrieve more than semantically similar text.

Ranking should consider:
- semantic and lexical relevance to the current problem;
- environment and version compatibility;
- verification level;
- recency where behavior is version-sensitive;
- success/partial/failure outcome;
- applicability and known limitations;
- evidence quality and provenance;
- whether the record has been superseded or contradicted.

A past failure can be useful evidence. It should be returned as a warning or negative experience, not hidden as though it never happened.

The result supplied to the LLM should be a bounded working context with references to durable records. Do not load the entire Set Database or entire history into the prompt.

## 8. Taxonomy and identity invariants

- Category IDs and Element IDs are stable; renaming a category must not invalidate references.
- An Experience has its own identity and may link to multiple categories and Knowledge Elements.
- Category membership is a relationship, not duplicated ownership of the Experience payload.
- Moving or reclassifying an Experience changes relationships and audit history, not its identity.
- Existing CRAI Item, Chunk, Generation, embedding, BM25, HNSW, Navigation, and provenance identities remain unchanged.
- A model-specific embedding is an index artifact, not the canonical identity or content of a Knowledge Element.
- Deletion should normally be tombstoning with retention and authorization policy, not silent physical erasure.

## 9. Safety, trust, and approval

Agent permissions must distinguish:
- reading local workspace data;
- reading external sources;
- creating a temporary candidate;
- persisting an Experience;
- changing shared Knowledge;
- changing taxonomy;
- superseding or tombstoning existing records.

Approval must bind to a specific operation, target, payload digest, requester, and expiry. An approved intent must not be mutable after approval. The UI should explain what will be stored, why, where it will be linked, which evidence supports it, and whether the write is reversible.

Routine low-risk candidate capture may be automatic in a private staging area. Publishing durable shared knowledge, importing sensitive external content, changing taxonomy, or superseding existing knowledge should follow explicit policy and may require user approval.

The transaction/commit mechanism is independent of this authorization decision. Do not display a user approval popup for every physical page or segment write.

## 10. Important failure modes and controls

| Failure mode | Why it matters | Required control |
|---|---|---|
| Hallucinated solution is stored as fact | Future agents repeat a false fix | Verification state, evidence links, quarantine |
| Environment mismatch | A fix for one Windows/product version breaks another | Explicit applicability and version constraints |
| Duplicate experiences | Search results become noisy and contradictory | Candidate matching and stable identity |
| Contradictory results | Different versions/configurations may behave differently | Conflict edges, scope-aware resolution, no silent overwrite |
| Category explosion | Taxonomy becomes unusable | Reuse-first policy and category creation threshold |
| Stale recommendation | Old fix may no longer apply | Version-aware ranking and supersession |
| Prompt/context bloat | Retrieval becomes expensive and distracts inference | Bounded top-k evidence and compact summaries |
| Sensitive data leakage | Logs may contain credentials or personal data | Redaction, access labels, retention controls |
| Writer loop / self-confirmation | Agent-generated claims reinforce themselves | Independent evidence requirements and provenance |
| Partial commit | Index and record state diverge after crash | Atomic publication and recovery invariants |
| Model/embedding coupling | Model change forces destructive rebuild | Stable canonical records and versioned vector namespaces |

## 11. What this is and is not

This architecture does:
- accumulate CRAI's verified problem-solving experience;
- attach experience to the existing knowledge taxonomy;
- improve future retrieval and task planning;
- preserve evidence, scope, history, and conflicts;
- remain independent of a specific inference model.

This architecture does not:
- extract every fact from the LLM's weights;
- automatically prove that an LLM-generated statement is true;
- fine-tune or update model weights;
- turn every document into a training example;
- guarantee that a past solution applies to a new environment.

Model fine-tuning, if ever desired, is a separate optional downstream project and is not required for this experience-learning loop.

## 12. Implementation sequence

1. Finalize logical schemas and stable identity rules without choosing the physical database page format.
2. Implement in-memory candidate normalization and validation contracts.
3. Define evidence references, redaction, provenance, and verification levels.
4. Implement taxonomy lookup, duplicate detection, conflict linking, and reuse-first classification.
5. Define Writer's bounded write-intent and permission interface.
6. Implement durable Experience storage only after Set DB transaction/commit semantics are approved.
7. Add retrieval ranking and bounded context assembly.
8. Add replayable fixtures and tests for duplicate, conflict, stale-version, rejection, approval, and crash-recovery cases.
9. Integrate with CRAI Agents behind a feature gate and compare retrieval quality before enabling automatic persistence.

No existing Knowledge store, model file, embedding, SQLite database, Elasticsearch index, or runtime is modified by this specification.
