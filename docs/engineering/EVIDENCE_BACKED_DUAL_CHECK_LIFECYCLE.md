# Evidence-Backed Dual Check and Elasticsearch Evidence Lifecycle

Date: 2026-12-22
Implementation branch: `crazy-ai/runtime-core`
Architecture baseline: `master` at `722a5653d844151cc19c710aa0233fd3ae79fb73`
Status: IMPLEMENTATION PLAN; no Knowledge Sync or corpus rebuild required

## 1. Goal

Implement claim-level Evidence-Backed Dual Check on top of the existing CRAI Knowledge and Elasticsearch Cognitive Workspace. The system must verify each answer claim against original source chunks and extracted supporting evidence, retain unresolved conflicts only while they are useful, and reclaim temporary Elasticsearch records as soon as a claim is resolved.

## 2. Critical baseline decision: reuse existing Knowledge

The implementation is based on the current `master` data and schema, not a fresh Knowledge Sync.

- Reuse existing SQLite Item/Chunk metadata and existing indexed Knowledge records.
- Reuse existing embeddings, vector/HNSW artifacts, BM25 data, chunk IDs, document IDs, and provenance.
- Do not trigger a full or incremental Knowledge Sync as part of this feature.
- Do not re-embed, re-chunk, re-extract, rewrite, or migrate the existing corpus.
- At query time, retrieve only the already-existing chunks needed for the current question and stage bounded temporary copies into the execution-scoped Elasticsearch workspace.
- New code must remain compatible with the current master Knowledge corpus. A Sync is only needed later if the corpus itself changes for an independent reason, not to activate Dual Check.

The branch is currently 382 commits ahead of master and 0 behind. The inspected backend files `cognitive_workspace.rs`, `main.rs`, `evidence_reasoning.rs`, and `evidence_envelope.rs` have the same content on master and this branch. Therefore the implementation must preserve the existing master backend behavior and add the feature without importing or replacing unrelated runtime branch changes.

## 3. Existing infrastructure to reuse

The master baseline already provides:
- Shared execution-scoped Elasticsearch indices: Documents, Evidence, Problems, AgentResults, Reasoning, Relationships, and Metadata.
- Workspace isolation by `workspace_id` and execution correlation.
- Bounded Bulk ingestion, bounded record/request sizes, bounded concurrent Bulk requests, and per-item acknowledgement handling.
- Workspace heartbeat/lease expiry and TTL orphan reclamation.
- Explicit delivery-ACK cleanup, deferred cleanup while Agent tasks remain active, and startup/background recovery.
- Bounded cross-index workspace retrieval.
- Existing Knowledge retrieval, evidence selection, and versioned Evidence Envelope persistence.

Do not create per-query Elasticsearch indices. Do not create a second parallel workspace implementation. Extend the existing WorkspaceManager and query execution flow.

## 4. Target execution flow

1. **Question and retrieval**
   - Keep the current deterministic Query Planner/Cognitive Core as policy authority.
   - Retrieve existing chunks from the current Knowledge corpus.
   - Stage source-document/chunk records and extracted evidence records into the current execution workspace.
   - Wait for successful per-item Elasticsearch Bulk acknowledgement before releasing corresponding read/serialization buffers.

2. **Claim drafting (Maker)**
   - LLM proposes a bounded list of atomic claims and the answer candidate.
   - Each claim has a stable per-execution ID, text, scope, and required evidence intent.
   - LLM output is untrusted proposal data, never proof.

3. **Independent evidence check (Checker)**
   - Checker receives the same immutable, bounded workspace snapshot containing both original source chunks and extracted evidence.
   - Checker independently evaluates each claim and returns claim/evidence assessments, rationale, scope, contradiction status, and source-family identity.
   - Do not treat Maker/Checker agreement as proof. Evidence must exist in the retrieved snapshot and directly support or contradict the claim.

4. **CrossCheck**
   - Validate all referenced evidence IDs against the workspace snapshot.
   - Check direct support, contradiction, scope/version/environment match, source-family independence, and duplicate/derived-source relationships.
   - Produce one of Supported, Contradicted, Conditional, or Insufficient per claim.
   - Preserve contradictory evidence rather than resolving by majority vote.

5. **Conflict and retry**
   - Unresolved claims enter a conflict state in Elasticsearch.
   - Search only for missing/independent evidence. Exclude already-seen chunk IDs; use document IDs as diversity hints rather than absolute exclusions.
   - Fetch additional source chunks from the existing Knowledge corpus, stage them into the same workspace, and run the next bounded check.
   - Retry at most two additional rounds by default. Stop earlier on budget, time, evidence, or record limits.
   - Never repeatedly ingest the same chunk or keep unbounded copies of the same source.

6. **Resolution and cleanup**
   - When a claim resolves, delete its temporary conflict/evidence payloads from the execution workspace using a narrowly scoped deletion operation.
   - Preserve a compact decision ledger/trace: claim ID, final status, evidence IDs, source families, retry count, conflict outcome, and timestamps.
   - Do not delete canonical Knowledge chunks, source documents, SQLite records, or global indices.
   - Unresolved conflicts remain only until execution delivery cleanup or workspace TTL expiry.
   - Final response delivery ACK triggers existing workspace cleanup. TTL remains the crash/disconnect fallback.

7. **Finalization**
   - Only Supported claims may be stated unconditionally.
   - Conditional claims must carry their scope/qualification.
   - Contradicted claims must be rejected or corrected.
   - Insufficient claims must be omitted or explicitly marked unverified.
   - Persist the final Evidence Envelope with references to durable provenance, not dependence on temporary workspace payloads.

## 5. Elasticsearch lifecycle and hard limits

Add an Evidence Lifecycle Manager as a focused layer over the existing WorkspaceManager. It must own lifecycle transitions, not duplicate transport/index management.

Required states:
- Drafted
- EvidenceGathering
- CrossChecking
- Conflict
- Resolved
- Finalized
- Expired

Required controls:
- Per-execution and per-claim evidence-count limits.
- Maximum claims, maximum retry rounds, maximum record bytes, and maximum total workspace bytes/records.
- Bounded search result count and context-token budget.
- Source-family deduplication and seen-chunk tracking.
- Conflict retention only while a claim is unresolved.
- Idempotent cleanup by workspace/claim/evidence identifiers.
- Safe behavior when deletion partially fails: retain the ledger, retry cleanup, and rely on workspace TTL as final fallback.
- Never delete a record outside the current workspace.
- Do not run broad index deletion or unscoped delete-by-query operations.
- Metrics for staged/read/deleted records, conflict age, retries, workspace bytes, and cleanup failures.

Initial limits should be configurable with conservative defaults and validated upper bounds. Tune only from measured workloads, not guesses.

## 6. Implementation work packages

### WP0: Baseline and compatibility audit
- Record master SHA and confirm current workspace APIs and cleanup semantics.
- Trace current Chat retrieval -> Documents/Evidence indexing -> evidence selection -> Evidence Envelope persistence.
- Identify exact source chunk/evidence record schemas and stable identifiers.
- Confirm no Knowledge Sync, re-embedding, or corpus migration is in the implementation path.

### WP1: Evidence data contract
- Define bounded Claim, EvidenceReference, EvidenceAssessment, SourceFamily, and ClaimDecision contracts.
- Include scope/version/environment fields and provenance IDs.
- Validate model output and all references before use.
- Add serialization and malformed-input tests.

### WP2: Workspace lifecycle primitives
- Extend WorkspaceManager with workspace-scoped, claim-scoped cleanup and bounded record accounting.
- Add conflict/decision record kinds and idempotent state transitions.
- Ensure cleanup cannot cross workspace boundaries.
- Keep existing delivery ACK and TTL cleanup behavior intact.

### WP3: Maker/Checker adapter
- Implement independent Maker and Checker prompts/adapters over the same ES-backed snapshot.
- Keep each model output separate and attributable.
- Add timeout, output-size, retry, and fallback policies.
- Do not permit the Maker to self-certify its claims.

### WP4: Claim CrossCheck
- Match assessments to evidence references.
- Enforce scope, source-family independence, contradiction and conditional rules.
- Map results to Supported/Contradicted/Conditional/Insufficient.
- Produce structured trace events and compact decision ledger.

### WP5: Conflict-driven retrieval
- Feed rejected/insufficient reasons into follow-up retrieval.
- Track seen chunk IDs and source-family identities.
- Keep document IDs as diversity hints.
- Reuse current SQLite/Knowledge retrieval path; no corpus rebuild.
- Enforce retry and evidence budgets.

### WP6: Resolved-conflict cleanup
- Delete temporary claim-specific conflict payloads after resolution.
- Keep minimal trace/ledger records until final response ACK/TTL.
- Add partial-failure and idempotency handling.
- Verify unrelated claims and workspaces remain untouched.

### WP7: Chat integration behind a safe gate
- Integrate only after isolated tests and existing Knowledge Sync result inspection.
- Preserve existing chat behavior as fallback when verification is not required or unavailable.
- Do not make a full Knowledge Sync a prerequisite.
- Keep the feature disabled or shadow-only until evaluation criteria pass.

### WP8: Evaluation and operational acceptance
- Unit tests for claim/evidence validation, scope, independence, contradictions, retries, quotas, and cleanup.
- Elasticsearch E2E tests for workspace isolation, conflict retention, resolution cleanup, TTL recovery, and delivery ACK.
- Chat E2E tests with supported, contradicted, conditional, insufficient, and unresolved cases.
- Compare answer grounding, false support rate, contradiction detection, latency, token usage, ES storage growth, and cleanup completion.
- Run Windows-native formatting, tests, and Clippy/CI. Do not claim success until results are green.

## 7. Acceptance criteria

- Existing Knowledge corpus is reused without any Sync/re-embedding/re-chunking.
- Maker and Checker both receive original source chunks plus extracted evidence from the same bounded ES workspace snapshot.
- Every final claim has validated evidence references and a deterministic decision state.
- Same-source or derived copies cannot inflate independent-source counts.
- Unresolved conflicts are retained for bounded retries; resolved temporary payloads are deleted.
- Canonical Knowledge data is never deleted by workspace cleanup.
- Workspace growth remains bounded and measurable.
- Cleanup is idempotent, workspace-scoped, and crash-safe through TTL.
- Existing Chat behavior and Evidence Envelope compatibility remain intact.
- Windows validation and relevant CI pass.

## 8. Explicit non-goals

- No full or incremental Knowledge Sync for this feature.
- No re-embedding, re-chunking, extractor rerun, or corpus rewrite.
- No Elasticsearch index-per-request design.
- No replacement of SQLite/Knowledge source-of-truth.
- No claim that two LLMs agreeing establishes truth.
- No live Chat rollout before evaluation.

## 9. Immediate next implementation step

Start with WP0 and WP1: map the existing master record shapes and query flow, then add the claim/evidence contracts and tests without changing Knowledge Sync or live Chat behavior. Follow with workspace-scoped cleanup primitives before enabling conflict-driven retries.
