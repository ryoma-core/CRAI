# Query-to-Answer Evidence Contract

Status: **Partially implemented; not complete**  
Logical proposal version: `cr-evidence-flow/1.0.0`  
Current persisted envelope: `cr-evidence-envelope/1.0.0`  
Scope: local Knowledge retrieval and grounded chat answers.

This contract connects the existing Query Planner, BM25/HNSW retrieval, immutable
Generation metadata, `RetrievedChunk`, `KnowledgeProvenance`, citation registry,
answer validation, and Reviewer output. It is additive: it does not replace the
current BM25/HNSW indexes, Generation manifests, or legacy chunk format.

## 1. Design invariants

1. Every chat turn that performs local Knowledge retrieval has one stable
   `query_execution_id`.
2. A retrieval candidate is not evidence until its chunk identity and available
   Generation/source lineage have been validated.
3. A citation ID (for example `K1`) is only a turn-local display alias. The
   durable identity is `provenance_id`, scoped by the immutable Generation and
   source hash when available.
4. An answer claim references zero or more evidence IDs. An evidence item may
   support multiple claims. Citation membership is not semantic entailment.
5. Reviewer verdicts reference claim IDs and evidence IDs, and record reviewer
   identity, policy/model version, and assessment scope.
6. Missing lineage remains explicitly incomplete. Never synthesize a Generation,
   source hash, section, or byte offset from a path or chunk ID.
7. Legacy conversations and legacy chunk stores remain readable. New metadata is
   optional and versioned.
8. A failed persistence write must not silently convert an unpersisted verdict
   into a durable approval.

## 2. End-to-end data flow

```text
User Query
  |
  v
QueryExecution
  | query_execution_id, normalized query, planner version, plan
  v
RetrievalRun
  | strategy, index/Generation identity, candidate budget, fallback reason
  v
RetrievalCandidate[]
  | chunk_id, document_id, rank, score, channel
  v
Validated Evidence[]
  | provenance_id, chunk_content_sha256, Generation/source lineage
  v
Citation Registry
  | turn-local citation_id -> evidence_id
  v
Answer Claims[]
  | claim_id, text, citation evidence_ids
  v
Reviewer Verdicts[]
  | claim_id, evidence_ids, assessment, rationale, reviewer version
  v
AnswerEnvelope
  | answer, grounding state, evidence references, review state
  v
Conversation Message Persistence
```

## 3. Versioned logical contracts

The following are logical JSON contracts. Rust structs and SQLite storage may use
different physical layouts, but serialization must preserve these semantics.

### 3.1 QueryExecution

```json
{
  "schema": "cr-evidence-flow/1.0.0",
  "query_execution_id": "uuid",
  "conversation_id": null,
  "user_query": "original user query",
  "normalized_query": "planner input",
  "planner": {
    "name": "query_planner",
    "version": "implementation version",
    "plan_id": "stable plan identity",
    "subqueries": ["query A"],
    "decomposed": false
  },
  "created_at_unix": 0
}
```

The original query is retained separately from normalized/planned queries.
Normalization must not overwrite user intent.

### 3.2 RetrievalRun and RetrievalCandidate

```json
{
  "retrieval_run_id": "uuid",
  "query_execution_id": "uuid",
  "strategy": {
    "name": "hybrid_rrf",
    "version": "1",
    "channels": ["bm25", "hnsw"],
    "fallback": null
  },
  "generation_id": "generation-id-or-null",
  "candidate_limit": 20,
  "candidates": [
    {
      "candidate_id": "stable run-local id",
      "chunk_id": "chunk-id",
      "document_id": "document-id",
      "rank": 1,
      "score": 0.0,
      "channel_ranks": {"bm25": 2, "hnsw": 1}
    }
  ]
}
```

Scores from different retrieval channels are not directly comparable. Preserve
channel ranks and the fusion strategy rather than pretending a fused score is a
raw BM25 or vector similarity score. If the current retriever cannot expose a
channel rank, omit it instead of fabricating it.

### 3.3 Evidence

```json
{
  "evidence_id": "provenance_id",
  "provenance_schema_version": 1,
  "document_id": "document-id",
  "source_path": "relative/source/path",
  "chunk_id": "chunk-id",
  "chunk_index": 0,
  "chunk_content_sha256": "64 lowercase hex characters",
  "generation_id": "generation-id-or-null",
  "source_sha256": "64 lowercase hex characters-or-null",
  "completeness": "source_manifest_linked",
  "retrieved_content_sha256": "64 lowercase hex characters"
}
```

For the current implementation, `evidence_id` maps to
`KnowledgeProvenance.provenance_id`. `retrieved_content_sha256` is the digest
of the exact retrieved chunk content. If context construction truncates content,
the evidence record must distinguish the full chunk digest from the exact
context excerpt digest and record that truncation occurred.

The existing `chunk_locator_only` state remains valid for legacy stores. Such
evidence may be cited with an explicit incomplete-lineage status, but must not be
reported as source-manifest-linked.

### 3.4 AnswerClaim and ClaimEvidence

```json
{
  "claim_id": "stable answer-local id",
  "text": "one independently reviewable factual claim",
  "evidence_ids": ["provenance-id"],
  "citation_ids": ["K1"],
  "classification": "knowledge_grounded"
}
```

Claim extraction is a separate stage from citation marker parsing. Until a
claim parser or structured generation contract is implemented, do not infer
claim boundaries from arbitrary sentence splitting and label the result as
ground truth. A heuristic claim set must carry its extraction method/version
and uncertainty.

### 3.5 ReviewerVerdict

```json
{
  "review_id": "uuid",
  "claim_id": "claim-id",
  "evidence_ids": ["provenance-id"],
  "reviewer": {
    "role": "Reviewer",
    "model_id": "model identity",
    "policy_version": "review policy version"
  },
  "assessment": "supported",
  "rationale": "review explanation",
  "evidence_quotes": [],
  "created_at_unix": 0
}
```

Allowed assessments are `supported`, `contradicted`, `insufficient`, and
`conflicted`. A verdict is not a semantic proof unless its evaluation method
has been independently validated. Preserve the distinction between lexical
signals, model Reviewer judgments, and deterministic domain verifiers.

### 3.6 AnswerEnvelope

```json
{
  "schema": "cr-evidence-flow/1.0.0",
  "query_execution_id": "uuid",
  "answer": "assistant answer text",
  "evidence_ids": ["provenance-id"],
  "claims": [],
  "review_verdicts": [],
  "grounding": {
    "citation_membership": "validated",
    "semantic_entailment": "not_evaluated",
    "evidence_gate": "review_required"
  }
}
```

The envelope records what was actually evaluated. Never set semantic entailment
to verified merely because citation IDs are valid or lexical overlap is high.

## 4. Persistence boundary

The User DB conversation message is the durable owner of the user-visible
assistant answer. The evidence envelope must be stored with that assistant
message, not reconstructed later from the active Knowledge Generation.

Target persistence shape:

- Keep `messages.content` unchanged for existing clients.
- Add nullable `messages.evidence_envelope_json` through an additive migration.
- The current implementation does this in User DB schema initialization and
  exposes the value as `evidence_envelope` in Conversation save/read APIs.
- Store `AnswerEnvelope` in metadata only for assistant messages that have one.
- Keep user/system messages and old assistant messages valid with null metadata.
- Conversation replacement must replace message metadata in the same transaction
  as message content.
- Conversation reads return metadata when present and omit/null it for legacy
  rows.
- Validate metadata schema/version and size before persistence.
- Do not store full retrieved chunk bodies in message metadata. Store immutable
  evidence identities and bounded excerpts only when required by an explicit
  retention policy.

Before migration, inspect every schema initialization path and existing
migration conventions. The migration must be idempotent and tested against both
a fresh database and a pre-existing User DB. No destructive table rebuild.

## 5. Runtime ownership and boundaries

| Stage | Owner | Required output |
|---|---|---|
| Query interpretation | Query Planner / Cognitive Core | QueryExecution |
| Candidate retrieval | Retriever | RetrievalRun candidates |
| Provenance validation | Provenance boundary | validated Evidence |
| Context injection | Context Builder | citation registry |
| Claim extraction | Answer/claim parser | AnswerClaim set with method/version |
| Independent review | Reviewer / semantic verifier | ReviewerVerdict set |
| Final gate | Answer Gate | explicit grounding and gate state |
| Durability | Conversation persistence | AnswerEnvelope metadata |

The Retriever owns ranking and retrieval-channel facts. The Provenance boundary
owns evidence identity and lineage validation. Context Builder owns turn-local
citation aliases. Reviewer owns assessments, not source identity. Persistence
owns the durable snapshot of the answer and its evidence references.

## 6. Compatibility and rollout

1. Introduce the logical contract and unit tests without changing index formats.
2. Add a query execution ID and retrieval trace to the chat request lifecycle.
3. Carry validated evidence identities through citation validation and reviewer
   input/output.
4. Add the nullable message metadata persistence path with additive migration.
5. Add round-trip tests for new metadata and legacy null metadata.
6. Add end-to-end tests proving one query execution can be traced to its answer
   claims, evidence, and reviewer verdicts.
7. Only after correctness is established, measure trace size and persistence
   overhead.

No rollout step requires rebuilding BM25, regenerating embeddings, rebuilding
HNSW, or reindexing the existing Knowledge corpus.

## 7. Acceptance criteria

- A chat turn has one query execution identity shared by planner, retrieval,
  evidence, and answer metadata.
- Every emitted citation resolves to exactly one evidence record in that turn.
- Every evidence record resolves to a validated provenance identity.
- Every reviewer verdict references existing claim/evidence IDs.
- Missing or legacy lineage remains explicit and cannot be upgraded by inference.
- Answer metadata survives conversation save/read round trips.
- Legacy messages without metadata remain readable and writable.
- Invalid schema versions, dangling IDs, and oversized metadata are rejected.
- Reviewer/gate state distinguishes citation membership from semantic
  entailment and deterministic verification.
- Tests cover empty retrieval, BM25 fallback, HNSW unavailable, duplicate chunks,
  legacy Generation-less stores, malformed lineage, retry/regeneration, and
  conversation replacement.
- Evaluation reports trace completeness, citation resolution rate, claim-evidence
  coverage, reviewer coverage, persistence round-trip rate, latency, and storage
  overhead.

## 8. Explicit non-goals

- Replacing BM25, HNSW, RRF, or current Generation publication.
- Rebuilding or migrating the existing chunk corpus.
- Treating every sentence as a verified claim.
- Treating Reviewer model output as ground truth.
- Storing a second copy of the entire Knowledge corpus in the User DB.
- Enabling a strict semantic gate before its precision/recall and false-block
  behavior have been evaluated.


## 9. Current implementation status (2026-12-02)

The current code is an initial end-to-end implementation slice. It does **not**
satisfy the complete acceptance criteria above and must not be treated as
Evidence Contract completion.

### Implemented

- Chat creates one `query_execution_id` and one `retrieval_run_id` per local
  Knowledge lookup.
- The response-local citation alias `K#` maps to the durable
  `KnowledgeProvenance.provenance_id`.
- The independent Knowledge Reviewer receives durable evidence IDs and returns
  claim verdicts linked to `claim_id` and `evidence_ids`.
- Reviewer atomic decomposition is requested as `atomic_claims`. Backend
  validation rejects unknown parent claims, unknown citation/evidence IDs,
  duplicate IDs, invalid verdicts, empty text, and parents with no atomic child.
  A failed or missing decomposition cannot produce an all-claims-supported
  status.
- Retrieval trace records the multi-query hybrid RRF strategy, query plan,
  active Generation ID when available, BM25 rank and score, HNSW rank and
  distance, fused final rank/score, and observed fallback reasons. The channel
  rank trace is bounded by the per-query channel candidate limit.
- The response's Evidence Envelope includes citations, candidate claims,
  Reviewer semantic verification, and RetrievalRun details.
- Durable citation records are now derived from the exact Context Builder
  `CitationSource` registry, not model-authored citation objects. Each K# alias
  is bound to the retrieved source's provenance ID and bounded excerpt digest.
- The versioned Evidence Envelope validator now runs in the chat completion path.
  It checks size, schema, evidence IDs, citation membership, claim references,
  and nested Reviewer references. Invalid envelopes are explicitly marked
  `contract_invalid` and the validation result is retained in QueryExecution.
- Evidence contract validation is appended to the project audit chain and
  Cross-System Ledger. Query events use the QueryExecution ID as their shared
  correlation ID instead of being grouped only by project.
- QueryExecution outcome now retains the bounded Evidence Envelope snapshot.
- Conversation persistence adds nullable `messages.evidence_envelope_json`.
  Existing User DBs are upgraded additively; Conversation save/read round trips
  carry the envelope through the Frontend.

### Independent execution persistence

The User DB now owns three independently queryable record sets:

- `query_executions`: one record per user Knowledge query, including planner
  version, original query, planned query list, project scope, lifecycle status,
  outcome, and timestamps.
- `retrieval_runs`: one record per retrieval attempt, linked to its
  QueryExecution and retaining Generation ID, strategy, top-k, and the full
  versioned metadata document.
- `retrieval_channel_hits` and `retrieval_fallbacks`: normalized child records
  for per-query BM25/HNSW rank/score data and observed fallback reasons.

Chat creates the QueryExecution before retrieval. RetrievalRun and its child
rows are committed in one transaction after retrieval. The QueryExecution is
then finalized with answer-gate and semantic-verification outcome metadata.
When the Frontend saves the assistant Conversation Message, the save
transaction validates both IDs and links both records to that message.
Message deletion detaches the records using `ON DELETE SET NULL`; the
execution records remain independently durable.

On backend startup, records left in `planned` or `retrieved` are marked
`interrupted` rather than being silently treated as completed.

### Not yet complete or not yet verified

1. Sentence-level extraction remains the initial candidate-generation stage.
   Atomic decomposition depends on the Reviewer model. Its semantic accuracy,
   split/merge errors, and evidence attribution still require a human-labelled
   benchmark with precision/recall and regression thresholds.
2. QueryExecution now has an independent User DB record containing the
   original query, planner version, planned query list, project scope, lifecycle
   status, timestamps, and final outcome. Incomplete records are marked
   `interrupted` on backend restart.
3. RetrievalRun now has an independent User DB record linked to QueryExecution.
   Channel ranks/scores and fallback reasons are normalized into child tables;
   the full versioned retrieval metadata is retained as JSON for forward
   compatibility.
4. Both chat completion and Conversation save validate the envelope.
   The save path validates all message metadata before opening the replacement
   transaction, preventing malformed metadata from replacing a previously saved
   conversation.
5. Reviewer identity/policy metadata, evidence quote offsets, and a durable
   audit history across answer regeneration still need stronger normalization.
6. End-to-end tests for chat -> Reviewer -> Envelope -> Conversation save/read,
   retry/regeneration, and deletion behavior remain outstanding.
7. The new Rust tests and Frontend build have been authored but have not yet
   been executed in the user's runtime.

The independent execution tables are stored in the User DB alongside Conversation
data. Their lifecycle is separate from the assistant message row; a dedicated
retention/cleanup policy for detached execution records remains future work.

No change in this implementation requires rebuilding the Knowledge corpus,
BM25 index, embeddings, HNSW artifacts, or Generation data.
