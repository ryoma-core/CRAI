# User-Centered Evaluation, Feedback, and Deterministic Regression

Status: policy and architecture contract. Runtime persistence and UI wiring are follow-up implementation work; this document does not claim those features are implemented.

## Objective

CRAI is evaluated through actual use. The primary answer-quality authority is the user's explicit judgment of CRAI's real answers, supported by durable execution history. The system must not require its developer or user to author and maintain a 50–100 case Human Gold Dataset before Evaluation can be useful.

Removing a mandatory Gold Dataset does **not** remove Evaluation. It changes the quality loop from pre-labeled answer scoring to continuous observation, user feedback, controlled comparisons, and objective deterministic checks.

## 1. Evaluation execution record

Each run should have a stable `evaluation_run_id` and preserve, where applicable:

- User question and relevant conversation/message IDs.
- Original answer and answer revision identity.
- Model ID, runtime/provider identity, runtime version, prompt/policy version, and generation parameters.
- Dataset version/fingerprint only when a dataset was actually used.
- Knowledge Generation ID, retrieval mode, query plan, candidate/evidence IDs, citations, and provenance.
- Reviewer model/configuration identity, findings, verdicts, and uncertainty flags.
- Start/end timestamps, stage durations, token usage, resource usage, retry/fallback information, and execution status.
- Feedback and correction events linked to the exact run and answer revision.

History is append-only from the user's perspective: a correction or approval creates a new event/revision and does not erase the original answer or prior Reviewer assessment.

## 2. User feedback model

Feedback is attached to an exact answer/run. The initial event categories are:

| Event | Meaning | Approval? |
|---|---|---|
| `incorrect_content` | User identifies a factual, logical, or procedural error | No |
| `insufficient_evidence` | Evidence/citation is missing, weak, irrelevant, or incomplete | No |
| `correction_requested` | User asks CRAI to revise or clarify the answer | No |
| `approved` | User explicitly accepts this answer revision | Yes |

Each event should record event ID, run ID, answer revision ID, actor, timestamp, optional reason/comment, and claim/evidence references when available.

Rules:

- A correction request is not approval.
- Silence or lack of feedback is unknown, never implicit approval.
- Approval applies only to the referenced answer revision.
- User feedback does not silently rewrite Knowledge, source trust, or authoritative claims.
- Any future promotion of a correction into persistent Knowledge requires a separate explicit governance workflow and provenance.

## 3. AI-assisted evaluation

The Reviewer can produce advisory findings such as:

- Unsupported or uncited claims.
- Citation identity or provenance mismatch.
- Evidence that does not appear to support the associated claim.
- Missing evidence, unresolved contradictions, or uncertainty.
- Likely omissions relative to the request.
- Suggested correction targets.

Persist the Reviewer identity, configuration, findings, evidence references, and execution time. The UI and APIs must distinguish `reviewer_assessment` from `user_feedback`.

The Reviewer must not:

- Mark its own answer as user-approved.
- Convert its own verdict into a gold label.
- Automatically resolve disagreement between Reviewers as truth.
- Change deterministic regression policy or Answer Gate thresholds based solely on its own score.

## 4. Repeated measurement and model/configuration comparison

Evaluation should support repeated runs and controlled comparisons across:

- Model and quantization.
- Runtime/provider and runtime version.
- System prompt/policy version.
- Temperature, context size, token limits, and other generation settings.
- Retrieval mode, embedding/reranker identity, and Knowledge Generation.
- Reviewer model/runtime/configuration.

Reports should include sample count, per-run values, mean, variance/standard deviation, p50/p95 latency, token usage, resource use, and paired deltas where tasks are comparable. Always show the configuration and corpus fingerprints. Do not claim a model is better when the compared runs used materially different task or evidence contexts.

Keep separate scorecards for explicit user feedback, AI Reviewer advisory findings, deterministic regression results, and operational performance/cost. Do not combine these into a single unqualified correctness percentage.

## 5. Deterministic Regression Gate

A Regression Gate is mandatory only where the expected result is objectively verifiable:

- Cargo tests, compiler/build checks, formatting/lint checks where configured.
- Configuration, schema, migration, and serialization validation.
- Arithmetic and unit-conversion fixtures with exact expected outputs and defined tolerances.
- Asset metadata, GLB structure, required-node/material/mesh constraints, and Bevy loading checks.
- Knowledge indexing/retrieval invariants and legacy compatibility.
- Recovery, checkpoint, crash/restart, idempotency, and active-Generation consistency.
- Security/ACL boundary tests and unauthorized-access rejection.

Each check must report `passed`, `failed`, or `unavailable`. Unavailable is not a pass. AI Reviewer output, LLM self-confidence, and user approval are not substitutes for deterministic tests.

## 6. Tier 0 delivery order

1. Evaluation execution and result recording.
2. Dataset, Model, and Runtime Configuration versioning.
3. Repeated measurement and statistical comparison.
4. Deterministic Regression Gate.
5. Knowledge / Bevy / Asset / Recovery E2E.
6. Evaluation and Security policy protection.

No Tier 0 item requires a Human Gold Dataset, 50–100 manually authored questions, pre-labeled expected answer claims, or pre-adjudicated Reviewer verdicts.

## 7. Optional offline datasets

Existing retrieval relevance datasets and answer-evaluation fixtures may remain available for targeted experiments and compatibility. They are optional and must be explicitly versioned and scoped. Their absence must not block Tier 0 or normal CRAI operation.

A path relevance label is not an answer correctness label. A Reviewer calibration label is not a user approval. A user correction is not an automatically authoritative Knowledge fact. Keep these records semantically separate.

## 8. Privacy, integrity, and retention

Evaluation records may contain private questions, source references, code excerpts, and user feedback. Apply the same project/user ACL boundaries as the underlying conversation and Knowledge data. Redact secrets from traces, avoid copying full source documents into evaluation records, enforce size limits, and make retention/deletion auditable. Preserve referential integrity when a conversation or source is deleted or access is revoked.

## 9. Implementation status boundary

This document defines the target contract only. Runtime event persistence, feedback APIs/UI, history queries, comparison reports, and authorization tests must be implemented and verified separately. Do not mark this capability complete based on documentation or existing offline benchmark code alone.
