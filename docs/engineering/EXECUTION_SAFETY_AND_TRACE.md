# CRAI Execution Safety, Trace, and Verification

This document records the executable scope of the current implementation. It deliberately distinguishes implemented behavior from integration work that still requires a paired Windows Agent, a game project, or runtime instrumentation.

## Runtime lock-order analysis

- `POST /api/runtime/locks/analyze` accepts bounded acquire/release traces grouped by thread.
- The analyzer derives lock-order edges and reports directed cycles as potential deadlocks.
- It rejects malformed identities, unmatched releases, and unsupported operations.
- `GET /api/runtime/locks/status` exposes the live lock-order graph.
- The backend wraps the AppState pipeline, snapshot-storage, project-lifecycle, and Asset Vision QA mutexes in `TrackedMutex`; the Axum request middleware scopes held-lock state across async worker-thread migration and records successful nested acquisitions.
- The live graph detects inversions after both orders have been observed. Unwrapped Tokio locks, `std::sync` mutexes, OS locks, and background tasks outside request scopes are not observed; this is not a universal process-wide lock interceptor.

## Program analysis

- Rust analysis preserves branch-local taint state for `if/else` and `match` arms and annotates findings and data-flow edges with path conditions.
- Direct named function calls and uniquely named Rust `impl` methods produce argument-to-parameter edges and interprocedural backward-slice propagation.
- Workspace reports also resolve unique direct named calls across indexed Rust files, preserving source paths and propagating backward slices across those file boundaries.
- This is a syntax-derived path model, not rustc MIR or a compiler-grade executable CFG. Cross-crate resolution, aliases, trait dispatch, macros, sanitizers, and full pointer/heap analysis remain outside this pass.

## Multi-agent arbitration evaluation

Arbitration evaluation reports total verdicts, evidence-grounded accept/reject verdicts, evidence-grounding rate, invalid verdict count, and deferral rate, including partial scores when an arbitration is rejected.

Accept/reject citations must resolve to exact evidence tokens in the supplied Reviewer/Tester/tool context. A missing or fabricated reference invalidates the arbitration and lowers the grounding score rather than being scored as agreement.

## Cognitive memory hierarchy

Consolidation now creates a deterministic hierarchy:

`tier root -> category cluster -> experience node`

Category cluster identifiers are normalized and bounded, with member count and mean confidence summaries. Similar experiences receive navigable, provenance-preserving Jaccard links (threshold 0.82); verified semantic/procedural experiences may receive `reinforces` relations. Retention scores use tier-specific exponential decay weighted by confidence and outcome evidence. Promotion into semantic/procedural tiers continues to require verified-success provenance. These links do not merge or delete source experiences and do not yet provide embedding-based contradiction resolution.

## Blender interactive review

- A succeeded Asset Job with an uploaded `asset.blend` can create an approval-gated `blender_interactive_review` job.
- After approval, the paired Windows Agent resolves the source job directory under the registered Asset Project root and launches the local Blender executable with that file.
- The original artifact is not modified by the review launcher.
- This opens Blender's desktop UI; it is not an embedded browser 3D viewport, and it requires the Agent to be running in an interactive Windows user session.

## Process quotas and sandbox boundary

`backend/src/compiler_check.rs` applies Windows Job Object process-tree termination to bounded Toolchain execution and now supports optional quotas:

| Environment variable | Meaning |
|---|---|
| `CRAI_TOOLCHAIN_MEMORY_LIMIT_MIB` | Windows Job Object job memory ceiling in MiB. Unset or `0` leaves the memory ceiling disabled. |
| `CRAI_TOOLCHAIN_CPU_LIMIT_PERCENT` | Windows Job Object hard CPU cap from 1 to 100 percent. Unset leaves the CPU cap disabled. |

These settings apply to backend Toolchain process trees. The Windows Asset Agent places Cargo, Bevy, and Blender worker processes in Job Objects. Each worker receives a finite memory ceiling of 75% of detected physical RAM, an 85% CPU hard cap, and an active-process limit of 16 by default. `CRAI_ASSET_MEMORY_LIMIT_MIB` and `CRAI_ASSET_CPU_LIMIT_PERCENT` override the memory and CPU defaults; `CRAI_ASSET_MAX_PROCESSES` overrides the process limit (valid range: 1..=1024). Explicitly setting any of these Asset Agent limit variables to `0` is rejected as invalid. Unset variables use the finite defaults. Interactive Blender Review removes only `KILL_ON_JOB_CLOSE` so the desktop process can outlive the Agent's local handle; the implementation reapplies and retains the active-process, memory, and CPU limits before releasing that handle.

Windows Job Objects contain the complete worker process tree and enforce configured CPU and memory ceilings. They do not provide filesystem or network isolation. Backend Toolchain execution refuses to start if Job Object containment cannot be established, even when optional quotas are unset; a suspended child is terminated rather than resumed outside containment.

## Runtime failover

General chat leases can use a configured fallback llama.cpp router when the primary router is unavailable:

| Environment variable | Meaning |
|---|---|
| `CRAI_RUNTIME_FAILOVER_URL` | Secondary llama.cpp router base URL. |
| `CRAI_RUNTIME_FAILOVER_TEXT_MODEL_ID` | Model ID already available or loadable on the secondary router. |

The selected lease carries its router URL and model ID, and the chat request, tokenizer budget measurement, and context budgeting use that URL. While failover is active, primary recovery probes are throttled to one attempt per 15 seconds so an unreachable primary does not add its network timeout to every chat request. Healthy fallback leases use a shared read path; the exclusive runtime-management gate is reserved for fallback activation/recovery, avoiding serialization of concurrent chat requests. Failover activation and primary recovery are emitted once per transition to the project audit ledger; runtime status exposes whether failover is currently active. The fallback is opt-in and does not automatically fail over separately configured Architect/Reviewer/Tester runtimes or the Asset/Vision profile.

## Persistent cross-system audit ledger

Project-scoped lifecycle operations append to `project_execution_audit` through the shared transactional audit writer. New records use a v2 SHA-256 hash over canonical JSON fields including event ID, actor, project, event type, resource, predecessor hash, timestamp, and details. Verification accepts legacy v1 records for continuity, reports v1/v2 counts, and explicitly notes that v1 did not bind event ID or actor.

## Unified project trace

`GET /api/projects/{project_id}/trace` returns a bounded time-ordered read model over:
- project execution audit events (including their hash-chain event hashes);
- Agent Runs and per-role outputs (Architect/Developer/Reviewer/Tester);
- DAG task dispatches and lease lifecycle;
- Asset Jobs linked to the Game Project;
- Asset Promotions;
- Query Executions;
- Retrieval Runs.

The endpoint is read-only. The UI exposes filtering, event details, and step-through playback of the recorded timeline in the Project Engineering workspace. Explicit UI actions (manual refresh, filter changes, event inspection/selection, and playback start/pause) are appended to the authenticated cross-system ledger as `source=ui` events; automatic polling and timer ticks are not recorded. This playback replays stored evidence only; it does not re-execute queries, Agent roles, dispatches, Blender jobs, or promotions. Deterministic execution replay still requires captured request inputs, role/model fingerprints, tool outputs, runtime settings, and explicit authorization.

## Blender-to-Bevy asset E2E

The approval-gated `asset_pipeline_e2e` job runs a selected Blender generation stage, captures QA and GLB validation reports, stores the output content-addressably, and then invokes a Bevy AssetServer reload/scene-spawn check against the exact uploaded GLB digest. The result is successful only when Blender export/QA, GLB container validation, and Bevy runtime checks all pass. CI unit tests validate the worker's policy and helper logic; they do not substitute for an actual Blender process, graphics/runtime environment, or paired Windows Agent execution.

## Gameplay and multiplayer E2E contract

The Asset Agent `game_e2e` harness now requires non-ignored tests in `tests/crai_e2e.rs` for:
1. startup;
2. scene spawn;
3. player input;
4. gameplay interaction;
5. multiplayer session establishment;
6. network state replication;
7. disconnect/reconnect recovery;
8. deterministic replay/state-hash consistency.

The harness validates test presence and runs the project-owned test target. CRAI cannot claim the game behavior passes until a paired Game Project contains these real integration tests and the approved job is executed on its Agent.

## Verification boundary

Repository commits do not constitute compiler or runtime verification. Cargo/TypeScript checks, Windows Blender launch, actual GPU failover, and gameplay networking must be exercised by the corresponding CI jobs or paired local Agent.


## System capability audit integrity

Shared Knowledge acquisition is protected by the system-scoped `knowledge.acquire` capability, separate from project-scoped workspace and process grants. Grant creation, use, and revocation are committed with their audit event in the same Agent DB transaction. The system audit stream is append-only at the SQLite trigger layer and uses a SHA-256 chain that binds event ID, grant ID, event type, actor, predecessor hash, timestamp, and canonical details JSON.

- `GET /api/system/permission-audit` lists the latest events and their hashes.
- `GET /api/system/permission-audit/verify` recomputes the complete chain and reports the first invalid event.
- Existing system audit rows are migrated in rowid order without deletion; the migration initializes their predecessor and event hashes once.

As with the project audit chain, this is tamper-evident against ordinary application-level mutation, not cryptographic protection against an administrator who can replace the SQLite database and recompute the entire chain.
