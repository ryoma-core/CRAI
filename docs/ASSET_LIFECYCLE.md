# CRAI Asset Lifecycle

## Asset Project conversation context

Creating an Asset Job snapshots the latest 12 Project conversation messages and up to five recent successful Asset Jobs. Message text is bounded to 1,200 Unicode characters each and the serialized context is capped at 24 KiB. The snapshot is stored in the Job's `parameters_json` under `_crai_context` and is included in the Local Asset Agent's Blender manifest.

Conversation content and generated summaries are reference data, not trusted instructions. A Job's context is immutable after creation so retries are reproducible.

## Revisions

`POST /api/asset-projects/{project_id}/jobs/{job_id}/revision`

Request body:

```json
{ "brief": "Describe the requested revision" }
```

The source Job must be succeeded, must belong to the Asset Project, and must have a stored `asset.glb` artifact whose path is present in its result. The new Job records:

- `parent_job_id` and a sibling-scoped `revision_number`
- source GLB path, SHA-256, and byte size in `parameters_json._crai_revision`
- source .blend checkpoint availability; workflows that require .blend reject missing checkpoints

The revision is created in `awaiting_approval`. It never overwrites the parent Job or its artifacts. Revision numbering is allocated while holding SQLite's write reservation.

## Promotion

`POST /api/asset-projects/{project_id}/jobs/{job_id}/promote`

Promotion remains explicit and requires a succeeded Job, a linked Game Project, a registered local Game Project directory, an online paired Agent, and a stored GLB artifact. The Agent validates the GLB, verifies SHA-256, confines the destination beneath the registered project root, stages the file, and publishes it without overwriting an existing file. Repeated promotion requests return the completed record or reuse the queued record. A failed promotion can be retried by an explicit subsequent request.

## Queue and leases

Jobs retain an operator-selected priority from 0 to 100. Queue ordering adds one aging point per five minutes, capped at 100, then uses creation time and ID as deterministic tie-breakers. The claim itself is one conditional SQLite UPDATE, so only one Agent can transition a queued row to running.

The Agent sends its normal heartbeat while polling and runs an independent 60-second heartbeat task while a Job is executing. This keeps long Blender/Bevy and Game E2E work from being reclaimed by the 30-minute stale-lease recovery solely because the worker is busy. If the Agent process or its heartbeat task stops, the stale-lease recovery can return the Job to the queue. The UI exposes both configured and effective priority.

## Verification boundaries

Unit policy tests cover priority aging and Unicode context bounds. Database concurrency, Agent crash recovery, actual Blender revision behavior, and Game Project promotion E2E still require execution against a running CRAI deployment and a paired Windows Agent.
