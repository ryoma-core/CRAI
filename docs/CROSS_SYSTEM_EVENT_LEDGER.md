# Cross-System Event Ledger

CRAI exposes an authenticated, append-only event ingestion contract for external
Blender, Game, UI, Runtime, Asset, Agent, and Knowledge producers.

## Endpoint

`POST /api/projects/{project_id}/events`

Required headers:

- `Content-Type: application/json`
- `x-crai-control-token: <control token>`

The caller must also hold a valid `workspace.write` permission grant scoped to
the project. The endpoint does not accept an Asset Agent device token as a
control token.

## Request

```json
{
  "source": "blender",
  "event_type": "scene.export.completed",
  "external_event_id": "export-2026-12-01-00042",
  "correlation_id": "asset-job-123",
  "actor": "blender-worker-01",
  "occurred_at_unix": 1796112000,
  "payload": {
    "scene": "Room_01",
    "artifact": "Assets/Room_01.glb",
    "sha256": "..."
  },
  "evidence_refs": [
    "sha256:...",
    "asset-artifact:..."
  ]
}
```

Fields:

- `source`: one of `blender`, `game`, `ui`, `runtime`, `asset`,
  `agent`, or `knowledge`.
- `event_type`: 1 to 128 ASCII letters, digits, dots, underscores, colons,
  or hyphens.
- `external_event_id`: producer-stable idempotency key, unique per project
  and source.
- `correlation_id`: optional cross-system workflow/job identifier.
- `payload.causation_id`: optional ID of an earlier event in the same project's
  ledger. CRAI validates that the parent exists before appending the child. The
  field is included in the payload hash, returned as a top-level trace field,
  and creates a directed parent-to-child causal edge. Parent references cannot
  point across projects or to future events.
- `actor`: optional producer identity. Defaults to `external:<source>`.
- `occurred_at_unix`: optional event time. If omitted, CRAI records receipt
  time. Future timestamps are limited to 24 hours of clock skew.
- `payload`: required JSON object. Payload plus evidence references is limited
  to 64 KiB.
- `evidence_refs`: up to 64 non-empty identifiers, each at most 256 bytes.

## Producer reconciliation

A producer can compare its bounded expected external IDs with the project ledger:

\`\`\`http
POST /api/projects/{project_id}/events/reconcile
Content-Type: application/json
x-crai-control-token: <control token>
\`\`\`

\`\`\`json
{
  "source": "blender",
  "expected_external_event_ids": ["export-2026-12-01-00042", "export-2026-12-01-00043"]
}
\`\`\`

The request accepts 1 to 500 unique IDs, each at most 128 bytes. It requires a project-scoped workspace.read grant and returns present event IDs/hashes plus missing producer IDs. It is read-only: reconciliation never inserts, repairs, or deletes ledger events.

## Idempotency and integrity

The same `project_id + source + external_event_id` with identical event
contents returns the original event as an idempotent replay. Reusing that key
for different contents returns HTTP 409.

Each project has an insertion-ordered SHA-256 hash chain. The event insert and
corresponding project audit record are committed in one SQLite transaction.
Updates and deletes are rejected by database triggers.

The project trace endpoint exposes `cross_system_integrity` with the number of
verified events, chain head, and the first failed event if integrity validation
detects a mismatch.

## Safety contract

Events are immutable evidence, not commands. The trace UI can inspect and
navigate events, but it does not re-run Blender, game, shell, or runtime actions.
Deterministic replay requires a separate explicit workflow with captured inputs,
runtime/model fingerprints, tool outputs, and approval.

## Example

Set the control token in the environment rather than writing it into scripts:

```bash
curl --fail-with-body -X POST "$CRAI_URL/api/projects/$PROJECT_ID/events" \
  -H "Content-Type: application/json" \
  -H "x-crai-control-token: $CRAI_CONTROL_TOKEN" \
  --data-binary @event.json
```

After ingestion, refresh the project's Unified Execution Trace to inspect the
event, follow its `causation_id` parent link, and verify the external ledger chain.
Because a child can only reference an already committed event, the causal graph
is acyclic by construction and does not require replaying any side effects.
