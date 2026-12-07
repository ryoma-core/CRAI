# CRAI 12-Area Engineering Status

**Platform baseline:** Windows 10/11 x64, Rust MSVC, NVIDIA CUDA, local llama.cpp, Blender, and Bevy.  
**Evidence rule:** source implementation, automated test coverage, and successful target-machine execution are separate states. No feature is marked runtime-verified without an actual Windows run.

| # | Area | Implemented foundations | Remaining engineering work |
|---:|---|---|---|
| 1 | Knowledge Intelligence | Entity identity keys, aliases, evidence-backed graph relations, temporal validity, confidence weighting, provenance-preserving traversal | Calibrate confidence, contradiction resolution, large-graph indexing and traversal benchmarks |
| 2 | Query & Reasoning | Query decomposition, adaptive top-K, BM25/ANN/Graph/Temporal/Symbol routing, evidence envelopes, deterministic checks | Multi-hop subgoal dependency planning, answer-level evidence completeness, retrieval/failure evaluation |
| 3 | Project Engineering | Parser-derived CFG, local data flow, heuristic taint, call index, interprocedural backward slicing, dependency and impact APIs, Rust unsafe-block/unsafe-function/FFI inventory | Points-to/heap/field analysis, borrow-aware aliasing, macro expansion, trait dispatch, compiler-grade semantics, Miri integration |
| 4 | DAG Scheduler | Persistent dispatch worker, leases, owner/epoch fencing, retries, resource-aware capacity, cycle detection, stale-run recovery | Multi-process stress, lease-expiry fault injection, fairness and starvation tests, deadlock telemetry |
| 5 | Multi-Agent | Architect/Developer/Reviewer/Tester roles, independent runtime identity checks, evidence validation, conflict consensus and arbitration | Windows process-level isolation, adversarial arbitration evaluation, disagreement calibration, model failure recovery |
| 6 | Cognitive Memory | Working/episodic/semantic/procedural hierarchy, provenance-gated promotion, deterministic consolidation, conflict links and retention scoring | Embedding-backed similarity, safe semantic merge, large-scale contradiction handling, longitudinal evaluation |
| 7 | Asset MCP | Paired Windows Agent, native folder picker, Blender interactive review, approval-gated jobs, current-user DPAPI credential storage, revoked-token fail-closed handling | Agent reconnect/upgrade E2E, desktop-session recovery, stronger Windows identity and sandbox controls |
| 8 | Asset Production | Job quotas, Job Objects, revisions, lineage, artifact hashes, QA/rework, promotion and GLB validation | AppContainer/restricted-token filesystem/network isolation, crash recovery, re-import verification and atomic revision rollback |
| 9 | Runtime Optimization | Runtime profiles, health probes, failover, lease-drained switching, KV-cache estimate, live VRAM input, context budgeting, Windows sequential inference benchmark, SQLite-backed cross-process RuntimeManager admission | Live per-process VRAM accounting, KV metadata validation, lease-expiry/crash-recovery contention tests, queue-aware routing, concurrent load and soak/failover tests under memory pressure |
| 10 | Game E2E | Blender structural QA, GLB validation, Bevy AssetServer load/spawn checks, animation and facial runtime harnesses | Gameplay assertions, deterministic replay, multiplayer session tests, physics validation and visual QA |
| 11 | Unified UI | Project trace, control-token-gated operations, bounded event playback, resource monitoring and runtime controls, UI navigation of backend causal-event neighborhoods | Unified cross-domain timeline, richer trace correlation, reproducible read-only replay and authorized rerun workflow |
| 12 | Cross-System Intelligence | Append-only SHA-256 event ledger, idempotent producer keys, causation links, evidence references, integrity verification API, bounded causal-neighborhood API, read-only producer reconciliation, global Agent action allowlist and approval gate, central Asset/Toolchain job admission, durable projection checkpoint schema and integrity-checked incremental rebuild/recovery API | Producer-specific reconciliation adapters, conflict handling, causal completeness, and policy enforcement across every external execution boundary |

## Recent additive implementation notes (2026-12-04)

The following source changes extend existing modules rather than creating parallel subsystems:

- Knowledge Acquisition and Searxng remote search share the same special-purpose IP rejection policy. Remote Searxng DNS answers are resolved once, rejected if any answer is non-public, and pinned into the HTTP client to reduce DNS-rebinding/SSRF exposure. Explicit localhost development endpoints remain supported.
- Workspace permission scope matching rejects non-normalized paths, traversal segments, drive-qualified paths, and backslash variants before applying path-prefix grants.
- Rust Project Engineering analysis now inventories syntactic unsafe blocks, unsafe function contracts, and foreign-function declarations. Findings are review candidates only; they do not claim compiler-grade proof of memory unsafety.
- Cross-System Intelligence exposes read-only ledger verification and bounded causal-neighborhood APIs. Trace output is bounded by scan size, event count, and depth, and reports incomplete ancestry when a parent falls outside the scanned window.
- Unified Execution Trace can request and display the causal neighborhood for a selected cross-system event. Playback remains read-only and does not execute recorded actions.

These are implementation additions, not evidence of target-machine verification. Build, test, Windows runtime, and Blender/Bevy E2E status must be recorded separately.

## Windows-only execution policy

- Backend, Frontend, local generation, embedding, Asset Agent, Blender, Bevy, tests, telemetry, and CI target Windows.
- GitLab verification jobs require a Windows x64 shell runner tagged `windows`.
- The backend never executes generated code directly. Code compilation/execution checks remain unavailable until a Windows-native isolated sandbox is implemented and tested.
- Windows Job Objects enforce process-tree and resource limits; they are not filesystem/network isolation.
- Historical non-Windows test records are not current runtime requirements or verification evidence.

## Verification state

The repository has received source changes, but the latest commits use `[skip ci]`. Therefore the Windows CI pipeline, Rust tests, frontend build, CUDA inference, Blender workflows, and Bevy E2E are **not yet verified at the current HEAD**. Run `.\test.ps1` on the Windows workstation and require a successful Windows GitLab Runner pipeline before closing the remaining work.

## Additive completion work (2026-12-07)

- Asset Agent paired credentials are now protected with current-user Windows DPAPI. Existing plaintext configuration is migrated after successful parsing, the protected file retains a restricted ACL, and replacement uses Windows MoveFileExW with replace-existing/write-through flags. DPAPI data is intentionally not portable across Windows users or workstations.
- Asset Agent stops further polling when the backend returns HTTP 401 or 403 for heartbeat or command/job polling. An already-running local job is not preempted solely by the heartbeat response; it remains subject to its existing cancellation, timeout, and process-tree termination path. The operator must revoke/re-pair before new work.
- Asset Agent control-plane requests now use a 15-second HTTP timeout separate from the 300-second job/transfer client, so long artifact operations do not inherit the control heartbeat timeout.
- backend/evaluation/Invoke-TwelveDomainAcceptance.ps1 now checks backend format/tests/release build, Asset Agent format/tests/release build, frontend lint/build when dependencies are present, and an optional project-owned Game E2E target. Its report preserves PARTIAL, SKIPPED, and NOT_MEASURED states rather than treating them as success.
- scripts/Test-CraiPowerShellSyntax.ps1 parses repository PowerShell scripts as part of the Windows acceptance run.
- scripts/Measure-CraiRuntimePerformance.ps1 records sequential model inference latency percentiles, request throughput, token usage when returned, GPU snapshots, and available NVIDIA compute-process memory. It is a sequential baseline only; concurrency, queue pressure, failover soak, and memory-pressure acceptance remain outstanding.
- Multi-Agent runtime circuit state is now persisted in the Agent SQLite database. A per-endpoint 10-second recovery lease prevents two backend processes from probing the same open-circuit endpoint simultaneously; semaphore capacity is still per process.
- Cognitive Memory now has a control-token-protected, keyset-paged export API for source experiences, profile, bounded lifecycle evidence, and deletion audit. The Intelligence Workspace exposes a complete paginated JSON export action.
- Cross-System Event Ledger now supports bounded, read-only producer reconciliation for up to 500 expected external event IDs. Project Trace exposes the reconciliation workflow and records its UI audit event when the caller also has write permission.

These additions are source changes and regression-test definitions. They are not Windows runtime verification: the commits use [skip ci], and the new DPAPI tests, acceptance runner, and runtime benchmark have not yet been executed on the target Windows workstation.


## Additive hardening (2026-12-07)

- Added a Windows AppContainer boundary probe that provisions/reuses a dedicated AppContainer profile, launches a suspended canary process with no extra capabilities, verifies the AppContainer token, and checks denial of a user-private canary file. This is diagnostic only; production Asset Agent workers still use Job Objects and do not yet receive AppContainer/restricted tokens. Network isolation is not verified.
- Tightened Game E2E structural discovery so constant assertions and direct self-comparisons do not satisfy required test categories. This improves the source-level gate but does not replace actual gameplay, multiplayer, replay, physics, or visual QA execution.
- RuntimeManager now acquires shared request-admission slots from the Agent SQLite database, with expiring leases and periodic renewal, so multiple Backend processes sharing that database do not each independently consume the full configured runtime capacity. Per-role Agent Runtime Pool semaphores remain process-local.

These changes are committed source and test changes. The Windows AppContainer probe, Rust suites, Blender/Bevy composite job, and multi-process runtime contention/expiry behavior still require execution on the Windows workstation. All commits use [skip ci].

## Global producer admission policy foundation (2026-12-07)

The cross-system ledger now invokes a shared policy module before accepting an
event. Current rules:
- GP-EVENT-001: producer source must be one of the registered domains.
- GP-EVENT-002: encoded event and evidence payload must remain within 64 KiB.
- GP-EVENT-003: evidence reference fanout is limited to 64.
- GP-EVIDENCE-001: security.*, permission.*, and policy.* events require at
  least one evidence reference. Runtime failover transitions remain trusted
  internal audit events whose primary/active endpoint and model details are
  recorded in the event payload; they do not currently attach separate
  evidence_refs. The earlier statement that runtime.failover.* required an
  evidence reference was inaccurate and has been corrected here.

This is a narrow first enforcement point for evidence ingestion. It does not
authorize commands, toolchain jobs, Blender execution, filesystem access,
network access, or agent actions. Those require separate policy checks at the
actual execution boundaries. The policy module has deterministic unit tests,
but they have not been executed on this commit because CI is skipped.

## Game E2E execution evidence runner (2026-12-07)

`scripts/Test-CraiGameE2E.ps1` runs the fixed project-owned command
`cargo test --locked --workspace --test crai_e2e -- --nocapture`, applies a
bounded timeout, and records the exact project HEAD, exit code, test output,
and execution result for all nine required categories. It does not generate
or modify the user's game harness. A passing category is only as strong as
the actual assertion body; inspect replay hashes, screenshot diffs, peer
replication, and physics evidence before accepting the result.

## API-backed browser workflow E2E (2026-12-07)

The Chromium DevTools harness now accepts a project ID and executes these
read-only API workflows from the actual CRAI browser origin using the current
session control token. The UI checks compare expected and rendered event sets,
verify detail/playback event identity, and exercise producer reconciliation.
Data-dependent skipped checks and screenshot capture failures now prevent a
complete PASS and produce PARTIAL instead. The harness exercises:
- project trace load and project identity validation;
- cross-system ledger integrity verification;
- runtime lock-order status;
- causal trace for an available cross-system event.

It also captures a browser screenshot. The harness does not mutate project
state, approve jobs, replay actions, or certify every timeline interaction.
With a project ID, it reports `PASS_API_WORKFLOW` only when required APIs and
data-dependent UI checks are exercised successfully and a screenshot is
captured. Missing event data or screenshot capture produces
`PARTIAL_INSUFFICIENT_EVIDENCE`.

## Game E2E evidence contract (2026-12-07)

The Windows runner now requires \`target/crai-e2e-evidence.json\` (override with
\`-EvidencePath\`) in addition to successful named Cargo tests. The schema
requires startup/scene/gameplay assertions, at least two multiplayer peers,
replication convergence, disconnect/reconnect success, deterministic replay
with identical 64-character SHA-256 state hashes, nonzero physics assertions,
and actual/baseline screenshot files. The runner computes pixel-difference
ratio from the image bytes using System.Drawing (per-channel tolerance 8) and
compares it to the declared maximum; the evidence JSON cannot self-report a
passing difference value. Missing or incomplete evidence fails acceptance.
The schema example is in
\`docs/engineering/GAME_E2E_EVIDENCE_SCHEMA.json\`. The runner validates evidence;
it does not fabricate it or create game-engine assertions.

## Asset Studio mutation authorization and audit (2026-12-07)

All Asset Studio write endpoints now require the configured
`CRAI_CONTROL_TOKEN` in `x-crai-control-token`. When an Asset Project is
linked to a Game Project, its user mutations additionally require a
project-scoped `workspace.write` grant for that linked Game Project. The
frontend forwards the current Intelligence Workspace session token and shows
a setup warning when no token is present.

The protected surface includes Asset Project creation/link changes, pairing
code issuance, directory-registration commands, Job creation/revision/
approval/cancellation/priority changes, conversation writes, promotion, and
Agent revocation. Agent-to-Backend operations remain authenticated with the
paired Agent token and are not replaced by the operator control token.

Job approval/cancellation, Revision creation, priority changes, Agent
revocation, and promotion/retry requests record audit and cross-system ledger
events in the same SQLite transaction as the corresponding state transition
when a linked Game Project exists. Promotion retries now have distinct
idempotency/audit event IDs. The backend fails closed when the control token
is missing or invalid.

Read-only Asset Project listings, Job/conversation reads, and artifact GET
URLs still use the existing local API trust boundary so the browser can load
images and downloads without custom header plumbing. They are not covered by
the new write authorization gate. Keep `CRAI_BIND_ADDR` on loopback; if the
Backend must listen on a non-loopback interface, put it behind an authenticated
private reverse proxy before exposing it to other machines.

These source changes have not yet been exercised against the user's Windows
Backend/UI runtime. The Asset Studio UI must receive the same session token
that is configured in the Backend environment.

## Global policy execution-boundary expansion (2026-12-07)

- Added a distinct `evaluate_non_job_execution` policy for the direct
  Compiler Check endpoint. It allows only the `compiler_check` surface and
  `cargo_check`/`cargo_test` operations, and the caller must first obtain a
  scoped `process.execute` grant. This is separate from durable Asset and
  Toolchain Job admission.
- Compiler Check create/list/detail endpoints now require the CRAI control
  token; project-scoped permission enforcement remains independently required.
- Asset Studio project listing, job/conversation reads, and artifact GETs now
  require the control token. Linked-project job/conversation/artifact reads
  additionally require `workspace.read`. Artifact downloads use an
  authenticated fetch and Blob URL instead of an unauthenticated anchor.
- Added `scripts/Test-CraiRuntimeMemoryPressure.ps1` as a bounded Windows
  host-memory pressure continuity test. It requires ShouldProcess confirmation,
  preserves a configurable free-memory reserve, records Backend chat
  continuity and optional GPU telemetry, and never terminates/reconfigures
  a CRAI runtime. It does not claim to inject allocations into llama-server.



The shared policy module is now called by Agent action validation and by
Asset/Toolchain job admission paths. It maintains a fixed Agent action allowlist,
requires approval-gated flows for patch proposals and durable Asset/Toolchain
jobs, validates the job class/type allowlist, and caps serialized job parameters
at 16 KiB. The Asset Workspace direct job endpoint and Agent-created Asset/
Toolchain requests both pass through the central admission policy before
persisting a job as `awaiting_approval`.

This is a request-admission control, not a replacement for the existing
project-scoped workspace permissions, one-time `process.execute` grants,
Asset job approval, OS process isolation, or worker-side validation. Every
execution boundary must retain its own permission and approval checks.


## Durable Cross-System Projection (2026-12-07)

- Added a per-project durable checkpoint for deterministic source/event-type count projections, including schema version, last processed ledger rowid, chain head hash, canonical count maps, checkpoint digest, and update time.
- Added authenticated `POST /api/projects/{project_id}/events/projection/rebuild`. It requires the CRAI control token and project-scoped `workspace.write`.
- Rebuild resumes from a valid checkpoint and verifies each newly consumed event against the previous hash and canonical SHA-256 event hash. Invalid checkpoint digests or missing anchors trigger a full rebuild from the immutable ledger.
- Projection persistence and ledger scanning run in one SQLite `BEGIN IMMEDIATE` transaction. A detected chain error aborts without persisting a partial checkpoint. The operation never mutates or replays ledger events.
- This is the first durable projection primitive, not complete producer reconciliation or game-data integration. Windows execution remains separately required.
