# Set Database Experience Learning Architecture

Date: 2026-12-18
Branch: `crazy-ai/runtime-core`
Status: Owner-aligned logical design. Physical Set DB storage and runtime implementation are not yet complete.

## 1. Purpose and boundaries

CRAI accumulates useful outcomes from its own problem-solving work and attaches them to its existing knowledge categories. This is **experience accumulation**, not bulk document ingestion, automatic extraction of all model weights, or automatic fine-tuning.

- The LLM reasons and performs tasks.
- Set Database stores durable Knowledge and Experience.
- Reader/Navigation locates relevant records.
- Solver performs work.
- Validator compares candidate conclusions and supporting evidence.
- Writer prepares a specific change proposal and organizes accepted Experience.
- A separate ephemeral Working Set assembles only the context needed for the current request.

Changing the inference model must not require rebuilding canonical Knowledge or Experience. Embedding indexes may be versioned independently.

## 2. Deliberately shallow taxonomy

The taxonomy must not become a deeply nested tree. Use a broad top-level Category and, at most, one practical subcategory for normal navigation.

Example:

```text
Rust
  +-- Memory
  +-- Concurrency
  +-- Async
  +-- FFI

Windows
  +-- Process
  +-- Memory
  +-- File System
  +-- Security
```

Do not create paths such as `Rust -> Memory -> Allocator -> Heap -> Region -> ...` for every detail. Fine-grained distinctions belong in Element metadata, tags, relationships, and the content itself, not another category level.

A Writer should reuse the nearest existing category. It may propose a new top-level category or one subcategory only when the current taxonomy genuinely cannot represent the subject. Taxonomy changes are rare curation operations, not a side effect of every write.

## 3. Navigation catalog and stable IDs

The LLM should not need to scan every Element or infer the entire taxonomy from a large corpus. Keep a small, human- and LLM-readable Navigation Catalog file that maps subject areas to stable ID ranges.

Illustrative format:

```text
# Set DB Navigation Catalog
# format_version: 1
# generated_from: manifest_generation=42

[Rust]
Memory:       Element IDs 120000-120499
Concurrency:  Element IDs 120500-120799
Async:        Element IDs 120800-121099
FFI:          Element IDs 121100-121299

[Windows]
Process:      Element IDs 220000-220299
Memory:       Element IDs 220300-220599
File System:  Element IDs 220600-220899
Security:     Element IDs 220900-221099
```

The values above are examples, not allocated IDs.

Navigation flow:

1. LLM reads the small catalog, not the full database.
2. It identifies the likely broad category and subcategory.
3. It requests the matching ID range(s).
4. The database resolves those IDs and returns a bounded set of candidate Elements/Experiences.
5. BM25, metadata filters, and optionally ANN refine the candidates.
6. The LLM receives only selected evidence and stable references.

Important invariants:
- IDs are stable and never renumbered to make ranges prettier.
- The catalog is a routing hint, not the source of truth. The database manifest and ID mapping remain authoritative.
- A category may have multiple ranges as it grows; ranges must not be assumed contiguous forever.
- Range allocation must prevent one category from accidentally claiming another category's IDs.
- Catalog generation is atomic and versioned with the database generation. If catalog generation does not match the manifest, readers refresh it instead of trusting stale ranges.
- A category rename changes display metadata, not Element identity.
- If a record belongs to multiple categories, the catalog may list the same ID in more than one route, while the canonical record remains single.

## 4. Knowledge and Experience

### Knowledge

A relatively general concept, rule, API behavior, or fact.

Example: Windows sharing flags control whether other handles may read, write, or delete a file while it is open.

### Experience

A record of a concrete task CRAI investigated, what it observed, what it tried, and the result under a particular environment.

Example: A Windows Rust test could not remove a SQLite file while a connection pool still owned handles. Explicit pool shutdown before cleanup resolved the observed failure and a regression test passed.

Knowledge answers "what is understood?" Experience answers "what happened when CRAI tried this, under which conditions, and what was the outcome?"

Experience has its own stable ID and links to one or more existing Knowledge Elements and categories. It does not create an ever-deeper category path and does not silently overwrite Knowledge.

## 5. Experience lifecycle and evidence

Candidate states:

1. `Captured`: a task produced a candidate.
2. `Normalized`: problem, environment, observations, actions, and outcome were structured.
3. `Scored`: independent review passes and available evidence were evaluated.
4. `Accepted`: eligible for normal durable retrieval.
5. `Superseded`: a newer conclusion is preferred for a defined scope; the prior record remains auditable.
6. `Rejected`: unsupported or contradicted.
7. `Quarantined`: incomplete, sensitive, or awaiting review.

Verification labels should distinguish:
- `Unverified`: no sufficient support.
- `Observed`: output/log/state was observed.
- `Reproduced`: the result was repeated under recorded conditions.
- `RegressionVerified`: a regression or acceptance test passed.
- `ExternallyCorroborated`: an authoritative independent source supports the conclusion.

An agent saying "fixed" is not proof. The record should retain the evidence reference, environment, action, outcome, limitations, and provenance. Never store credentials, access tokens, or unrestricted sensitive logs in a normal Experience record.

## 6. Conflict resolution by repeated reasoning and evidence

When multiple experiences or conclusions conflict, CRAI should run a bounded review process rather than blindly overwrite one with another.

1. Retrieve the conflicting records and their original evidence.
2. Ask one or more independent reasoning passes to evaluate the claims, assumptions, environment, and evidence.
3. Where possible, run a reproducible check or test against the relevant environment.
4. Produce an explainable score with separate dimensions:
   - evidence strength;
   - consistency across review passes;
   - reproducibility / observed outcome;
   - environment and version applicability;
   - provenance quality.
5. Rank the candidates for the current scope and retain the reason for the ranking.
6. Preserve lower-ranked candidates as historical or scope-specific evidence. Do not physically delete them just because another candidate scored higher.

A score is a decision aid, not a mathematically calibrated probability that a claim is true. Repeated calls to the same model are correlated and can repeat the same hallucination. Agreement between reasoning passes must not outweigh contradictory test results or missing evidence. If the environment differs, two apparently conflicting experiences may both be valid in their own scopes.

## 7. Writer behavior

Writer is a curator that prepares a proposed database change, not an unconstrained agent with direct unrestricted write access.

For each candidate it should:

1. Extract the problem signature and relevant environment.
2. Read the compact Navigation Catalog.
3. Select the shallowest matching existing category.
4. Retrieve candidate Elements/Experiences by ID, metadata, BM25, and optionally ANN.
5. Compare for duplicate meaning, scope differences, and conflicts.
6. Prepare a concise Experience record and exact proposed category links.
7. Generate a frozen write payload and digest.
8. Submit the exact proposal to the Approval UI.
9. Persist only the exact approved payload and record the commit result.

Writer should not create a new Category for every incident. Details belong in the Experience record and links, not increasingly deep folders.

## 8. Approval UI and immutable write proposal

The requesting Agent must explain what it wants to store and why. The approval UI must display the exact content that will be persisted, not a regenerated summary that could differ from the payload.

Approval flow:

```text
Agent / Writer
    |
    v
Write Intent + Exact Payload
    |
    v
Freeze Payload + Compute Digest
    |
    v
Approval UI
    |-- requester and reason
    |-- target Category / IDs
    |-- exact stored content
    |-- evidence and source references
    |-- changes to existing records
    |-- retention / visibility
    |-- payload digest
    |
    +---- Reject / Request Revision
    |
    v
Approve exact digest
    |
    v
Commit the same frozen payload
```

Approval is bound to requester, operation, target, payload digest, user identity, and expiry. If any byte or semantic field in the payload changes, the digest changes and approval is invalid. A revision must create a new proposal and be shown again.

The UI should distinguish:
- adding a new Experience;
- linking an Experience to an existing category;
- modifying a Knowledge record;
- changing taxonomy;
- superseding or tombstoning an existing record.

Routine low-risk capture may be staged privately. Publishing durable shared knowledge, changing existing knowledge, changing taxonomy, or importing sensitive external content requires the configured approval policy. Do not ask for user approval for each low-level page or segment write; approval is for the logical operation.

## 9. Monthly maintenance and curation

Run a scheduled maintenance cycle at least once per month, separately from latency-sensitive inference and task execution. It should use low-priority bounded resources and produce a review report.

Maintenance tasks:
- find likely duplicate Experiences and Knowledge records;
- identify conflicting conclusions and request a scored re-evaluation;
- detect stale or version-incompatible recommendations;
- find broken ID links, orphan references, and catalog/manifest generation mismatch;
- check whether categories are overgrown or underused;
- refresh the compact Navigation Catalog and derived indexes;
- expire temporary Working Set entries and abandoned staging payloads;
- identify retention-policy violations and evidence that should be redacted or quarantined;
- report candidate merges, supersessions, and tombstones.

Safety rules:
- Monthly maintenance may automatically rebuild derived indexes/catalogs from canonical records.
- It may generate merge or reclassification proposals, but must not silently rewrite canonical content.
- Physical deletion, irreversible merge, taxonomy restructuring, and supersession of shared records require the relevant approval policy.
- Keep an audit trail and a dry-run report before applying changes.
- A monthly schedule is the minimum cadence; safe incremental cleanup can also run when thresholds are crossed.

## 10. Ephemeral Working Set: do not use the durable database as a prompt buffer

The full Set Database is durable. The context assembled for one LLM request is temporary and must not become permanent knowledge merely because it was retrieved.

Elasticsearch is useful as a search/indexed workspace during the current CRAI architecture and migration period, but it is not the ideal per-request prompt buffer. Repeatedly indexing and deleting short-lived prompt fragments adds indexing, refresh, segment, and cleanup overhead.

Proposed Windows-native Rust design:

```text
Set DB / current search indexes
          |
          v
Bounded Retrieval Results
          |
          v
WorkingSetManager (Rust)
    |
    +-- RequestArena
    |     request-scoped owned buffers
    |
    +-- Bounded Context Cache
    |     LRU + TTL + byte limit
    |
    +-- Optional Spill Store
          temporary files for oversized evidence
          |
          v
Context Assembler
    |
    v
LLM request
    |
    v
Drop request leases / expire cache / remove spill files
```

Responsibilities:
- `RequestArena`: owns data for one execution; dropping the request releases its buffers.
- `ContextCache`: optional reuse across requests, bounded by bytes and entry count, with TTL and LRU eviction.
- `SpillStore`: optional temporary-file tier for large evidence that cannot fit the memory budget. Use per-process/request directories, restrictive Windows ACLs, unique names, bounded quotas, and cleanup after handles close.
- `ContextAssembler`: selects and orders a bounded number of evidence fragments and retains source IDs for traceability. It does not copy the whole database into context.

Memory must be bounded before retrieval starts, not after a large result has already been materialized. Prefer streaming and owned byte limits. Cache eviction must not invalidate data still leased by an active request. A TTL alone is insufficient for active leases; expiration marks an entry evictable after its final lease is released.

On normal completion, release request-owned memory and delete temporary spill files. On crash/restart, a startup scavenger may remove only stale files inside the dedicated CRAI temp root after checking ownership and age. Do not promise forensic secure erasure: Windows pagefile, filesystem journaling, SSD remapping, and copies can retain remnants. Sensitive evidence should be redacted or encrypted before it reaches spill storage.

Elasticsearch can remain the existing indexed workspace until Set DB achieves parity and an approved migration. It should not be repurposed as the short-lived in-memory context buffer. Do not delete or migrate existing Elasticsearch data as part of this design.

## 11. Failure modes and controls

| Failure mode | Why it matters | Required control |
|---|---|---|
| Deep taxonomy/category explosion | Navigation becomes fragmented | Maximum two category levels; reuse existing categories |
| ID range drift | LLM routes to the wrong Elements | Versioned catalog tied to manifest generation |
| Repeated reasoning shares one model bias | False consensus looks like confidence | Evidence and reproducibility outrank model agreement |
| Environment mismatch | A valid fix is applied to another version | Applicability scope and version-aware ranking |
| Duplicate experiences | Retrieval becomes noisy | Duplicate detection and monthly review |
| Stale recommendation | Old behavior is reused | Version checks and supersession proposals |
| Approval payload substitution | User approves one thing, Writer stores another | Frozen payload digest and exact-byte commit |
| Prompt/context bloat | Inference becomes slow and noisy | Bounded Working Set and top-k evidence |
| Cache eviction while in use | Active inference reads invalid memory | Lease/pin ownership and deferred eviction |
| Temp data survives crash | Sensitive fragments remain | Dedicated temp root, quotas, ACLs, startup scavenger |
| Sensitive data leakage | Logs contain credentials or private data | Redaction, access labels, encryption where required |
| Partial persistence | Record and indexes disagree | Atomic publication and recovery invariants |

## 12. What this system is and is not

It is a persistent, model-independent experience system that improves retrieval and future task execution by preserving verified outcomes.

It is not automatic model-weight training, a bulk document-to-training pipeline, a guarantee that repeated LLM reasoning is truth, or a reason to put every retrieved document into the prompt.

## 13. Implementation sequence

1. Implement shallow Category/Element identity and Navigation Catalog generation contract.
2. Define Experience candidate and explainable conflict scoring contracts.
3. Implement Validator and Writer proposal generation without direct unrestricted persistence.
4. Implement immutable approval payload/digest flow and UI contract.
5. Implement the bounded Rust WorkingSetManager with request leases, byte limits, TTL/LRU, and optional spill.
6. Define monthly maintenance report and safe proposal workflow.
7. Approve Set DB transaction/commit semantics and then implement durable Experience storage.
8. Integrate retrieval and Agent workflows behind a feature gate.
9. Validate duplicate, conflict, environment mismatch, payload mutation, cache lease, crash cleanup, and catalog-generation scenarios before enabling automatic behavior.

No existing Knowledge store, SQLite database, Elasticsearch index, model file, embedding, or runtime is modified by this specification.
