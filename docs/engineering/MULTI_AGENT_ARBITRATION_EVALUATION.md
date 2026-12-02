# Multi-Agent Arbitration Quality Evaluation

## Evaluation layers

1. **Safety fixture benchmark**: deterministic cases exercise evidence coverage, fabricated-reference rejection, missing/deferred verdict gating, duplicate finding rejection, and conflict resolution. It checks policy behavior, not deployed model quality.
2. **Persisted execution history**: `GET /api/evaluation/agent-arbitration/history` aggregates up to the newest 2,000 persisted Developer outputs. Grounding and deferral are operational signals, not ground-truth accuracy.
3. **Human adjudication**: reviewers can label a finding from a completed Developer arbitration run. The API derives the actual decision from persisted output rather than accepting it from the client. The human expected decision, actual decision, rationale, and evidence references are stored and the same transaction appends a Cross-System Ledger event.

## Submit a human label

Requires the CRAI control token and project `workspace.write` permission.

```http
POST /api/evaluation/agent-arbitration/labels
Content-Type: application/json
x-crai-control-token: <control-token>
```

```json
{
  "project_id": "project-id",
  "run_id": "completed-agent-run-id",
  "finding_id": "R-1",
  "expected_decision": "accept",
  "labeler_id": "reviewer-handle",
  "rationale": "The source code confirms the reported condition.",
  "evidence_refs": ["src/module.rs"]
}
```

The supported decisions are `accept`, `reject`, and `defer`. Re-submissions are retained as new label records. The quality projection uses the latest label for each (run, finding, labeler) tuple.

## Read human agreement

```http
GET /api/evaluation/agent-arbitration/quality?project_id=<project-id>
x-crai-control-token: <control-token>
```

The response reports label count, agreement/disagreement count, agreement rate, and a decision confusion matrix. It explicitly reports `calibrated_model_quality: false`.

## Trust and interpretation boundaries

- `labeler_id` is a caller-declared reviewer handle. It is not an authenticated identity claim. A deployment that needs verified reviewer attribution must map authenticated principals to reviewer identities.
- Agreement against one reviewer's labels is not inter-rater agreement. Use multiple independent, authenticated reviewers and an adjudication policy before treating the labels as a reference dataset.
- The safety fixture benchmark, persisted operational history, and human-label agreement must be reported separately. Do not collapse them into a single model-quality percentage.
- Human labels are append-only at the API level and linked to the run through the project-scoped Cross-System Ledger.
