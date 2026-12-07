# CRAI 12-Domain Completion Matrix

**Target platform:** Windows 10/11 x64, Rust MSVC, local llama.cpp, NVIDIA CUDA, Blender, and Bevy.  
**Branch policy:** changes are committed directly to `master`.  
**Evidence policy:** implementation, unit tests, Windows verification, and connected-system E2E are separate states. **Platform readiness and later game-project integration are separate milestones:** no actual game project is to be created or modified during platform construction.

This matrix is the acceptance contract for the twelve CRAI capability areas. A domain is not complete merely because its source files or UI panels exist.

## Status vocabulary

- **Implemented:** source code exists and is wired into the application.
- **Unit-tested:** relevant deterministic tests execute successfully.
- **Windows-verified:** the current commit has a successful report from the supported Windows workstation.
- **E2E-verified:** the connected external runtime or real project completes the workflow.
- **Complete:** all domain-specific exit evidence below exists and known limitations are documented.
- **Blocked:** a required external runtime, device, or operator evidence is unavailable. Missing future game-project evidence must not block or be misreported as a failure of the reusable platform itself.

## Twelve-domain acceptance gates

| # | Domain | Existing foundation | Remaining completion evidence |
|---:|---|---|---|
| 1 | Knowledge Intelligence | Typed graph entities/relations, aliases, temporal validity, claim-backed paths, confidence policy | Operator-provided entity/relation fixtures; contradiction and temporal-boundary tests; confidence calibration report; large-graph traversal benchmark |
| 2 | Query & Reasoning | Intent planner, adaptive BM25/ANN, Graph/Temporal/Symbol routes, answer evidence gate | Per-mode retrieval and answer evaluation on operator-provided cases; evidence completeness and abstention checks; stable generation fingerprints |
| 3 | Project Engineering | Parser-derived symbol/dependency graph, Rust CFG, dataflow, taint, impact and backward slicing | Per-language precision/recall; unresolved/ambiguous reference reporting; Windows compiler cross-check; explicit unsupported-language boundaries |
| 4 | DAG Scheduler | Persistent worker, leases, fencing, retry backoff, cycle detection, recovery | Multi-process claim contention; lease-expiry and worker-kill fault injection; fairness/starvation; restart and idempotency evidence |
| 5 | Multi-Agent | Architect/Developer/Reviewer/Tester roles, runtime pools, evidence arbitration | Distinct endpoint and model identity proof; persistent circuit recovery; distributed per-endpoint half-open lease; cross-process capacity remains per-process; adversarial arbitration fixtures; human-adjudicated disagreement report |
| 6 | Cognitive Memory | Working/episodic/semantic/procedural/archive tiers, provenance-gated promotion, consolidation, authenticated bounded source export | Longitudinal retention tests; contradiction-safe merge; embedding similarity evaluation; export/deletion and rebuild verification |
| 7 | Asset MCP | Paired Windows Agent, authenticated pairing, current-user DPAPI credential storage, revoked-token fail-closed handling, approval-gated jobs, interactive Blender workflow | Pair/reconnect and desktop-session recovery; cancellation and upgrade E2E; authorization and audit verification |
| 8 | Asset Production | Job quotas, Windows Job Objects with a new kill-on-close worker test; AppContainer diagnostic now verifies TokenIsAppContainer and Job Object membership before resuming a suspended child, tests explicit workspace read/write ACLs and a loopback probe; artifact hashes, revisions, QA, promotion; Asset Studio mutation authorization and audit | Production AppContainer/restricted-token supervisor integrated into every Asset Agent worker; per-job ACL grant/revoke lifecycle; network egress certification; hostile-child process-tree tests; Blender revision recovery; GLB re-import into the linked Bevy project; atomic rollback; Windows validation |
| 9 | Runtime Optimization | VRAM budget, KV-cache estimate, model routing, primary/failover leases, Windows sequential and concurrent inference benchmarks, SQLite-backed cross-process request-admission leases, operator-assisted failover transition probe, live /props and nvidia-smi telemetry with minimum sample-coverage gate, Backend /api/chat continuity harness requiring an observed failover activation and recovery transition to the configured primary URL, bounded host-memory-pressure continuity runner with a minimum-free-memory reserve | Windows execution of per-process VRAM and runtime KV metadata checks (the telemetry runner now supports expected cache K/V types, GPU-layer count and process PID validation, returning PARTIAL when requested fields are not exposed); lease-expiry/crash-recovery contention tests beyond the existing stale-lease recovery test; queue-aware priority/fairness; Windows execution of bounded memory-pressure test and measured p50/p95/p99 under actual failover |
| 10 | Game E2E Platform | Reusable Bevy E2E contract, nine-category structural/nontrivial assertion gate, Windows Cargo execution/evidence runner, run-scoped provenance, GLB/Bevy loading checks, animation runtime helpers | A CRAI-owned engine-neutral Rust Adapter SDK now defines typed run identity, adapter and evidence contracts, and validation for stale provenance, missing categories, failed assertions, replay mismatch, unsafe artifact paths and timeout values. SDK tests are included in the Windows acceptance runner. Remaining: a runnable CRAI-owned engine fixture exercising host-runner timeout/cancellation/process-tree rejection and malformed evidence end-to-end; real game integration remains deferred. Real gameplay, multiplayer, replay, physics, and visual acceptance belong to the later game-integration phase and do not block platform readiness |
| 11 | Unified UI | Intelligence, Asset, Evaluation, Project Engineering and Trace workspaces; unified event timeline, read-only evidence playback, causal trace, Cognitive Memory export and Producer Event Reconciliation controls; Engineering trace E2E plus a dedicated Asset Studio CDP runner for authenticated reads, SHA-256-verified artifact downloads and opt-in approval/cancel UI workflow | Run both browser suites on Windows with real data and a safe approval fixture; verify all critical routes, complete write workflows, trace-to-artifact navigation, and safe replay with explicit approval |
| 12 | Cross-System Intelligence | Append-only hash-chained ledger, idempotency, causation/evidence links, bounded producer reconciliation, global job/action admission policy, linked-project authorization, durable projection checkpoint schema, integrity-checked incremental projection rebuild and checkpoint recovery API | Producer-specific reconciliation adapters and coverage, conflict resolution policy, projection consumers and cross-domain causal completeness; later connection to actual game data |

## Platform-first scope for domains 8-12

- Domain 8: implement the native worker supervisor, AppContainer/restricted-token launch boundary, per-job ACL grant/revoke lifecycle, process-tree ownership, crash recovery and artifact transaction semantics. Real game asset production is deferred.
- Domain 9: implement generic VRAM accounting, KV-cache metadata validation, telemetry sampling, failover state machine, and shared resource admission/scheduling. Real game workload tuning is deferred.
- Domain 10: implement a reusable game-test contract, engine adapters, assertion primitives, evidence schema/provenance and runner conformance fixtures. Actual game-project connection is deferred.
- Domain 11: finish the platform UI, supported API integrations, operator workflows, navigation, error/recovery states and browser E2E. Game-production workflow integration is deferred.
- Domain 12: complete the event ledger, authorization boundaries, durable projections, checkpoints, deterministic rebuild and recovery. Actual game producer data integration is deferred.

## Latest foundation work (2026-12-07)

- Domain 10: added `game-e2e-sdk` as an engine-neutral Rust crate. It defines `RunIdentity`, `GameE2eAdapter`, typed evidence, strict provenance/category/assertion/replay/path validation, and deterministic unit fixtures. The twelve-domain Windows acceptance runner now formats, tests, and release-builds this SDK. These checks are source-level gates only until run on Windows; timeout/cancellation process-tree behavior still belongs to the host runner and is not certified by this SDK alone.

- Domain 8: the AppContainer diagnostic now verifies token identity, private-file denial, and a loopback connection attempt with zero explicit capabilities. It is still not wired into production Asset Agent worker launch; full network isolation and filesystem grants for Blender dependencies remain unproven. Strict mode remains fail-closed.
- Domain 9: live telemetry now enforces a configurable minimum sample-coverage ratio (default 80%) and fails instead of passing a short/incomplete sample set. Backend continuity now requires an observed false-to-true failover transition and a later true-to-false transition whose active URL matches the configured primary. These scripts remain unexecuted on the user's Windows runtime. Missing KV allocator fields are reported as not exposed, not inferred from n_ctx.
- Domain 10: the Windows runner now rejects missing/stale evidence JSON, requires the evidence run_id to match the current invocation, requires git_head to match the exact target project HEAD, and validates peer count, replication/reconnect, matching deterministic replay hashes, screenshot/baseline artifacts and pixel-difference bounds, and physics/gameplay assertions. During platform construction, validate this contract with a CRAI-owned conformance fixture and negative fixtures only. The user's actual Bevy game project remains deferred until all reusable platform technologies are complete.
- Domain 11: the Chromium harness now compares correlation/producer filter results against expected event sets, checks expanded detail and playback event identity, and exercises producer reconciliation. Missing data-dependent UI checks or screenshot capture produce PARTIAL rather than PASS. Approval/write workflows and complete route coverage remain pending.
- Domain 12: policy checks event admission, Agent action allowlists, approval-gated Patch/Asset/Toolchain actions, and Asset/Toolchain class/type/parameter limits on all identified durable Job insertion paths: direct Asset Workspace creation, Agent-created Asset/Toolchain jobs, Asset revisions, and QA-generated rework jobs. Asset Studio user mutations now require the control token; when an Asset Project is linked to a Game Project, the same actions also require project-scoped workspace.write. Approval, cancellation, revision, priority, Agent revocation, and promotion/retry outcomes are written to the linked project's audit/ledger transaction. This closes the revision/rework insertion gap found during the 2026-12-07 audit. If an automatic QA rework exceeds the 16 KiB parameter policy, the original Job result is retained and the follow-up is recorded as blocked rather than rolling back the result transaction. Remaining non-Job execution surfaces, OS-level enforcement, and full producer evidence/projection reconciliation remain pending.

These changes are implementation foundations. The runtime telemetry runner now validates requested `/props` cache K/V and GPU-layer metadata against operator expectations, and checks the requested runtime PID in NVIDIA compute-process samples; missing requested fields are PARTIAL rather than silently passing. No Windows, Blender, Bevy, browser, or runtime acceptance result is implied by their presence. All new commits use [skip ci], so they have not been validated by CI.

## Current known boundaries

1. Knowledge graph confidence weights are policy weights, not calibrated probabilities. Entity extraction is upstream; fuzzy candidates are not automatically merged.
2. Project Engineering analysis is parser-derived. It is not compiler-grade C++/Rust semantic analysis and does not provide complete heap/alias, macro, template, or trait-dispatch resolution.
3. Runtime circuit health, half-open recovery leases, and the shared RuntimeManager request-admission slots are persisted in SQLite. The separate per-role Agent Runtime Pool semaphore remains process-local. Neither mechanism nor separate role prompts proves independent inference.
4. Windows Job Objects constrain process trees and resource use. They do not restrict filesystem or network access. Do not describe the current worker boundary as a strict filesystem/network sandbox until an actual isolation mechanism is implemented and tested.
5. The Game E2E platform must be independently testable with CRAI-owned conformance fixtures. Real gameplay assertions and game-specific visual baselines are a later integration gate; test names or non-empty screenshots alone are not meaningful gameplay or visual assertions.
6. Runtime performance is not a source-code property. It requires measurements on the target machine and configured models.
7. Event Ledger records evidence and causality. Global Policy gates producer ingestion, Agent action allowlists, and every identified durable Asset/Toolchain Job insertion path, including revisions and QA rework. It does not replace project permissions, one-time process.execute grants, worker-side OS isolation, or policy enforcement for non-Job external execution surfaces.

## Windows acceptance runner

Run from the repository root:

~~~powershell
.\backend\evaluation\Invoke-TwelveDomainAcceptance.ps1
~~~

To install the locked frontend dependencies before lint/build:

~~~powershell
.\backend\evaluation\Invoke-TwelveDomainAcceptance.ps1 -InstallFrontendDependencies
~~~

To include a real game workspace:

~~~powershell
.\backend\evaluation\Invoke-TwelveDomainAcceptance.ps1 -InstallFrontendDependencies -GameProjectPath 'D:\Path\To\Game'
~~~

To include the Windows AppContainer boundary probe and a concurrent direct-runtime soak (the runtime must already be running and the query file must contain representative prompts):

~~~powershell
.\backend\evaluation\Invoke-TwelveDomainAcceptance.ps1 -RunAppContainerProbe -RunRuntimeSoak -RuntimeModelId $env:CRAI_TEXT_MODEL_ID -RuntimeQueriesFile '.\runtime-queries.txt' -RuntimeSoakConcurrency 4 -RuntimeSoakDurationSeconds 300
~~~

The AppContainer probe is diagnostic only and does not mean production Asset Agent workers are isolated. The direct runtime soak measures concurrent inference but does not exercise Backend SQLite admission or failover transitions. Both results are reported separately from the 12-domain completion state.

The runner checks repository PowerShell syntax, backend formatting/tests/release build, Asset Agent formatting/tests/release build, and frontend lint/production build when dependencies are available. Runtime inference measurements are collected separately with scripts/Measure-CraiRuntimePerformance.ps1 and docs/engineering/RUNTIME_PERFORMANCE_BENCHMARK.md. It can optionally run the project-owned `crai_e2e` integration target. The JSON report records the Git HEAD, working-tree state, command exit codes, elapsed times, output tails, and domain-level evidence boundaries.

`PASS` means every requested command completed successfully. `PARTIAL` means a requested optional surface (frontend dependencies or real game project) was not run. `FAIL` means an executed acceptance command failed. A backend suite pass is not independent certification of all six backend domains. Runtime Performance, Blender pairing, Windows sandboxing, and browser/game E2E remain separate gates.

## Completion policy

- Never convert `NOT_RUN`, `SKIPPED`, `NOT_MEASURED`, or `PENDING_WINDOWS_VALIDATION` into `PASS`.
- Never claim independent Multi-Agent reasoning from role names or prompts alone.
- Never describe Job Objects as a filesystem/network sandbox.
- Never claim Asset Production complete before a linked-project GLB re-import succeeds.
- Never claim the Game E2E platform ready from structural discovery alone; do not require the user's real game project to finish the reusable platform.
- Never claim Runtime Optimization complete without a target-machine workload report.
- Do not introduce a mandatory Golden Dataset. Evaluation inputs remain operator-provided and human feedback remains separately attributed.
