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

## Windows acceptance invocation

The unified runner is `backend/evaluation/Invoke-TwelveDomainAcceptance.ps1`. It always runs backend, Asset Agent, and Game E2E SDK formatting/tests/builds, plus frontend lint/build when dependencies are installed. Optional live checks are explicitly selected.

For the broad non-destructive and bounded-resource pass, prepare the following first:

- Start CRAI Backend and the local inference runtime.
- Open CRAI Asset Studio in Edge/Chrome started with remote debugging port 9222.
- Set the existing Asset Project ID and control token. The Agent lifecycle probe creates and revokes one temporary test Agent; it does not modify the Asset Project itself.
- Prepare a small query workload file with non-empty prompts and confirm the target runtime model ID. `runtime-acceptance-queries.example.txt` is a workload-only starter template, not a Golden Dataset: it has no expected answers or fixed scoring labels.
- Review the memory-pressure allocation before enabling it. The test reserves host memory and can reduce available RAM temporarily.

Example:

```powershell
$AssetProjectId = 'YOUR_EXISTING_ASSET_PROJECT_ID'
$RuntimeModelId = 'YOUR_RUNTIME_MODEL_ID'
$WorkspaceProjectId = 'YOUR_DISPOSABLE_WORKSPACE_PROJECT_ID'
$WorkspaceTestFilePath = '.crai-e2e/final-acceptance.txt'
Copy-Item .\docs\engineering\runtime-acceptance-queries.example.txt D:\RYOMA-AI\Config\acceptance-queries.txt -Force
$RuntimeQueriesFile = 'D:\RYOMA-AI\Config\acceptance-queries.txt'
$secureToken = Read-Host 'CRAI control token' -AsSecureString
$tokenPointer = [Runtime.InteropServices.Marshal]::SecureStringToBSTR($secureToken)
try { $env:CRAI_CONTROL_TOKEN = [Runtime.InteropServices.Marshal]::PtrToStringBSTR($tokenPointer) }
finally { [Runtime.InteropServices.Marshal]::ZeroFreeBSTR($tokenPointer); $secureToken.Dispose() }

powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\backend\evaluation\Invoke-TwelveDomainAcceptance.ps1 `
    -Full `
    -RunRuntimeMemoryPressure `
    -RunAssetPipelineE2E `
    -ConfirmAssetPipelineExecution `
    -RunWorkspaceWriteBrowserE2E `
    -ConfirmDisposableWorkspace `
    -WorkspaceProjectId $WorkspaceProjectId `
    -WorkspaceTestFilePath $WorkspaceTestFilePath `
    -AssetProjectId $AssetProjectId `
    -RuntimeModelId $RuntimeModelId `
    -RuntimeQueriesFile $RuntimeQueriesFile `
    -RuntimeProcessId (Get-Process llama-server -ErrorAction Stop | Select-Object -First 1 -ExpandProperty Id) `
    -InstallFrontendDependencies
$acceptanceExitCode = $LASTEXITCODE
Remove-Item Env:CRAI_CONTROL_TOKEN -ErrorAction SilentlyContinue
Write-Host "Acceptance process exit code: $acceptanceExitCode"
```

`-Full` enables AppContainer probes/lifecycle, Asset Agent pairing/heartbeat/revocation API lifecycle, read-only browser E2E, disposable workspace-write E2E, Asset Studio E2E, runtime soak/telemetry/failover continuity, and the normal build/test suites. The explicit `-RunAssetPipelineE2E -ConfirmAssetPipelineExecution` flags create and approve one disposable `asset_pipeline_e2e` job, then wait for Blender generation, independent GLB validation, and the linked Bevy reload check. It deliberately requires the separate `-RunRuntimeMemoryPressure` opt-in. A report can still return `PARTIAL`: that is intentional while live Blender-to-Bevy generation, outbound network-egress certification, local Agent process reconnect, priority-class scheduling, and the remaining domain-specific evidence are outstanding. A core suite PASS is never promoted to a twelve-domain completion PASS.

## Twelve-domain acceptance gates

| # | Domain | Existing foundation | Remaining completion evidence |
|---:|---|---|---|
| 1 | Knowledge Intelligence | Typed graph entities/relations, aliases, temporal validity, claim-backed paths, confidence policy; read-only repeated retrieval evaluation now reports precision@k, source-path recall, MRR, evidence provenance, duplicate IDs, and top-k stability across repeated queries | Windows execution of operator-labeled confidence calibration and exclusive-predicate temporal-conflict diagnostics; large-graph traversal benchmark; run the new retrieval evaluation with a repository-specific labeled JSONL dataset |
| 2 | Query & Reasoning | Intent planner, adaptive BM25/ANN, Graph/Temporal/Symbol routes, answer evidence gate | Per-mode retrieval and answer evaluation on operator-provided cases; evidence completeness and abstention checks; stable generation fingerprints |
| 3 | Project Engineering | Parser-derived symbol/dependency graph, Rust CFG, dataflow, taint, impact and backward slicing | Per-language precision/recall; unresolved/ambiguous reference reporting; Windows compiler cross-check; explicit unsupported-language boundaries |
| 4 | DAG Scheduler | Persistent worker, leases, fencing, retry backoff, cycle detection, recovery; independent-SQLite-pool single-winner claim test | Execute multi-process contention on Windows; lease-expiry and worker-kill fault injection; fairness/starvation; restart and idempotency evidence |
| 5 | Multi-Agent | Architect/Developer/Reviewer/Tester roles, runtime pools, evidence arbitration, Ryoma Decision Constitution, hard two-round peer review, SQLite-backed cross-process per-endpoint capacity leases with TTL renewal, OS child-process owner-kill recovery regression, bounded human-adjudicated disagreement examples | Execute Windows process-level capacity recovery test and collect at least ten operator-adjudicated labels with evidence/rationale; verify identity governance and cross-run calibration |
| 6 | Cognitive Memory | Working/episodic/semantic/procedural/archive tiers, provenance-gated promotion, consolidation, authenticated bounded source export; read-only retrieval repeatability evaluation and privacy-preserving longitudinal metadata snapshot comparison are available | Execute snapshots across controlled Sync interruption/resume cycles; contradiction-safe merge; embedding similarity evaluation; export/deletion and rebuild verification across repeated user sessions |
| 7 | Asset MCP | Paired Windows Agent, one-time pairing-code consumption helper and expiry tests, current-user DPAPI protect/unprotect tests, revoked-token fail-closed handling, approval-gated jobs, interactive Blender workflow | API lifecycle acceptance exercises one-time pairing, authenticated heartbeat, replay denial and revocation with cleanup; backend tests cover concurrent one-time code consumption; Windows DPAPI round-trip tests added. Execute these on Windows; local Agent process reconnect/desktop-session recovery; cancellation and upgrade E2E; authorization and audit verification |
| 8 | Asset Production | Per-job AppContainer supervisor is wired to the strict background Blender generation path; CreateProcessW + STARTUPINFOEX + SECURITY_CAPABILITIES; suspended launch, exact token SID/restricted-state checks, per-worker kill-on-close Job Object, durable SID-scoped ACL recovery, concurrent-worker preservation, workspace/source/extension ACL lifecycle, actual TokenCapabilities inspection rejecting internetClient/internetClientServer/privateNetworkClientServer, artifact hashes/revisions/QA/promotion; Asset Research Jobs with Wikipedia/Wikidata adapters, source hashes/licenses, editable approved Design Briefs, and approval-gated handoff to existing Asset Jobs | Execute `Test-CraiAssetPipelineE2E.ps1` against a disposable linked Bevy Asset Project to verify real Blender generation, independent GLB validation, and exact Bevy reload; execute loopback and non-loopback private-interface egress denial probes on Windows; public Internet access is denied by the enforced absence of internetClient capability; hostile descendant and forced-supervisor termination evidence; Blender revision recovery; fault injection for ACL restore, profile deletion and nested Job assignment; malformed-journal fail-closed and concurrent startup-recovery serialization tests are implemented but await Windows execution |
| 9 | Runtime Optimization | Runtime profiles, health probes, failover, lease-drained switching, KV-cache and tiered-memory estimates, cross-process RuntimeManager admission, Windows sequential/concurrent/soak benchmarks, host/process CPU-RAM-GPU-VRAM-disk-network telemetry, Agent/LLM admission telemetry, rule-based bottleneck diagnosis, adaptive DAG dispatch and host-wide LLM admission throttling | Run Resource Intelligence collector and verify sample freshness/attribution; calibrate CPU/RAM/VRAM/GPU/disk/network/LLM diagnosis with controlled pressure; execute two-Backend shared-admission contention and recovery; validate adaptive LLM/DAG limits, expiry/hysteresis, per-process VRAM and actual inference latency; run concurrent load, failover, and soak under memory pressure
| 10 | Game E2E Platform | Reusable Bevy E2E contract, nine-category structural/nontrivial assertion gate, Windows Cargo execution/evidence runner, run-scoped provenance, GLB/Bevy loading checks, animation runtime helpers, engine-neutral Rust Adapter SDK, bounded host process runner with timeout/cancellation and Windows kill-on-close Job Object containment | SDK evidence validation rejects malformed/incomplete JSON; host-runner lifecycle fixtures cover normal exit, nonzero exit-code propagation, zero-timeout rejection, timeout, cancellation, and (Windows-only) descendant cleanup after parent termination. Execute these tests on Windows and verify an actual Bevy adapter with a disposable conformance fixture. Real game integration remains deferred. |
| 11 | Unified UI | Intelligence, Asset, Evaluation, Project Engineering and Trace workspaces; unified event timeline, read-only evidence playback, causal trace, Cognitive Memory export and structured Producer Event Reconciliation; disposable workspace approval/apply/rollback E2E; Asset Studio artifact integrity; trace-to-Asset-Studio job navigation | Execute the browser suites on the target Windows workstation with a disposable Workspace Project linked to the disposable Asset Project; verify all critical routes, complete UI write workflows, artifact navigation, and safe replay with explicit approval |
| 12 | Cross-System Intelligence | Append-only hash-chained ledger, idempotency, causation/evidence links, bounded producer reconciliation, global job/action admission policy, linked-project authorization, durable projection checkpoint schema, integrity-checked incremental projection rebuild and checkpoint recovery API; disposable-project E2E now exercises ingestion, idempotent replay, conflict rejection, strong event_type/payload_sha256 reconciliation, causal trace, and ledger verification | Execute the new Windows producer E2E against a disposable Project; add producer-specific Blender/Game/Runtime/Knowledge adapters and verify their real event coverage, conflict policy, projection recovery, and cross-domain causal completeness |

## Platform-first scope for domains 8-12

- Domain 8: implement the native worker supervisor, AppContainer/restricted-token launch boundary, per-job ACL grant/revoke lifecycle, process-tree ownership, crash recovery and artifact transaction semantics. Real game asset production is deferred.
- Domain 9: implement generic VRAM accounting, KV-cache metadata validation, telemetry sampling, failover state machine, and shared resource admission/scheduling. Real game workload tuning is deferred.
- Domain 10: implement a reusable game-test contract, engine adapters, assertion primitives, evidence schema/provenance and runner conformance fixtures. Actual game-project connection is deferred.
- Domain 11: finish the platform UI, supported API integrations, operator workflows, navigation, error/recovery states and browser E2E. Game-production workflow integration is deferred.
- Domain 12: complete the event ledger, authorization boundaries, durable projections, checkpoints, deterministic rebuild and recovery. Actual game producer data integration is deferred.

## Latest foundation work (2026-12-07)

- Domain 4: added an independent-file SQLite contention test proving exactly one scheduler claim wins across separate pools. This is a deterministic concurrency fixture; separate OS-process and worker-kill stress evidence remains outstanding.
- Domain 7: extracted one-time pairing-code consumption into a transaction helper with expiry, replay, and concurrent-pool tests; added Windows DPAPI current-user round-trip/corrupt-ciphertext tests and a disposable Agent API lifecycle acceptance for pairing, heartbeat, replay denial, revocation, and revoked-token rejection.
- Domain 8: the production supervisor now inspects the actual TokenCapabilities list and rejects internetClient, internetClientServer, and privateNetworkClientServer before resuming the worker. Added corrupt-journal fail-closed and concurrent startup recovery lifecycle tests, plus a real approved Blender â GLB validation â linked Bevy reload E2E runner. The AppContainer boundary probe now verifies a host-reachable non-loopback listener is unreachable from the worker, in addition to loopback denial and production TokenCapabilities rejection.
- Domain 9: added a shared SQLite admission FIFO test that holds the first lease and proves later waiters cannot bypass the earlier waiter. The unified acceptance runner can now execute runtime telemetry, concurrent soak, failover continuity, and bounded memory-pressure checks.
- Domain 12: the unified acceptance runner now reports `full_acceptance_complete` separately and cannot label the twelve-domain platform complete from core compile/test success alone.
- Domain 10: added `game-e2e-sdk` as an engine-neutral Rust crate. It defines `RunIdentity`, `GameE2eAdapter`, typed evidence, strict provenance/category/assertion/replay/path validation, and deterministic unit fixtures. The twelve-domain Windows acceptance runner formats, tests, and release-builds this SDK. These checks are source-level gates only until run on Windows; host-runner process lifecycle remains a separate target-platform gate.

- Domain 8: the strict background Blender path is now wired through the per-job AppContainer supervisor. It validates the actual AppContainer/restricted token and exact SID, assigns a per-worker kill-on-close Job Object before resume, grants job-scoped source/workspace/extension ACLs, and performs SID-scoped crash recovery. The supervisor remains limited to background Blender generation; generic Cargo/npm/Python/Bevy launchers and interactive desktop Blender remain fail-closed in required mode. Loopback and non-loopback private-interface denial probes, plus the real Blender/GLB-to-Bevy E2E, are implemented and await Windows execution; ACL restore, profile deletion, and nested Job assignment fault injection remain outstanding.
- Domain 1: added a read-only temporal conflict evaluation endpoint that compares only operator-declared mutually exclusive predicates and requires overlapping valid-time intervals. It returns candidate conflicts for review without mutating claims. Added a read-only confidence calibration endpoint that evaluates stored relation weights against operator-supplied correctness labels and reports Brier score, log loss, expected calibration error, reliability bins, and an input fingerprint. It does not auto-adjust policy weights or treat labels as ground truth. The deterministic metric tests require backend execution.
- Domain 9: added ignored child-process fixtures invoked by parent tests to exercise real separate-OS-process priority contention and forced owner termination followed by deterministic lease-expiry recovery. These are implemented test paths and still require Windows execution. Live telemetry enforces a configurable minimum sample-coverage ratio (default 80%) and validates requested runtime PID/model metadata when exposed. Missing KV allocator fields are reported as not exposed, not inferred from n_ctx. Shared SQLite admission supports Background/Normal/Interactive priorities, stable FIFO tie-breaking, bounded 30-second aging, and additive legacy FIFO schema migration. Runtime request classes route interactive chat and asset image analysis as Interactive, Agent execution and knowledge processing as Normal, and background asset Vision QA as Background. Added independent SQLite-pool contention coverage for priority ordering, deterministic aging promotion, and persisted expired-lease recovery after pool restart; these simulate separate Backend stores/process state but do not replace a real OS-process termination/restart run. Windows execution and live multi-process contention evidence remain pending.
- Domain 10: the Windows runner rejects missing/stale evidence JSON, requires evidence run_id to match the current invocation and git_head to match the exact target project HEAD, and validates multiplayer, deterministic replay, screenshots, physics, and gameplay assertions. The CRAI-owned conformance fixture must verify the evidence contract; the user's actual game project remains deferred.
- Domain 11: the Chromium harness compares correlation/producer filter results against expected event sets, checks expanded detail and playback event identity, and exercises producer reconciliation. Missing data-dependent UI checks or screenshot capture produce PARTIAL rather than PASS. Approval/write workflows and complete route coverage remain pending.
- Domain 12: policy checks event admission, Agent action allowlists, approval-gated Patch/Asset/Toolchain actions, and Asset/Toolchain job insertion paths. Asset Studio mutations require the control token and linked-project write permission. Remaining non-Job execution surfaces, OS-level enforcement, and full producer evidence/projection reconciliation remain pending.

These changes are implementation foundations. The Agent pool now has independent-SQLite-pool contention fixtures, but no real OS-process contention result is implied. No Windows, Blender, Bevy, browser, or runtime acceptance result is implied by their presence. All commits use [skip ci], so they have not been validated by CI.

## Current known boundaries

1. Knowledge graph confidence weights are policy weights, not calibrated probabilities. Entity extraction is upstream; fuzzy candidates are not automatically merged.
2. Project Engineering analysis is parser-derived. It is not compiler-grade C++/Rust semantic analysis and does not provide complete heap/alias, macro, template, or trait-dispatch resolution.
3. Runtime circuit health, half-open recovery leases, shared RuntimeManager admission, and per-role Agent Runtime Pool capacity leases are persisted in SQLite. The process-local semaphore is an additional local fast gate; cross-process capacity still requires real OS-process contention and owner-termination acceptance.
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

## OCI validation findings and remediation (2026-12-07)

The uploaded `OCI-TEST-LATEST.log` was produced from commit `4e08353e` in full mode on Ubuntu 24.04.5 (2 vCPU, approximately 952 MiB RAM, 4 GiB swap). The run completed with 2 PASS and 3 FAIL:

- PASS: Asset Agent Python QA (18 tests).
- PASS: Docker Compose configuration.
- FAIL: Backend Cargo Check and Backend Cargo Test, both blocked by the same four Rust compile errors.
- FAIL: Frontend Docker image build, blocked by two TypeScript errors in `IntelligenceWorkspace.tsx`.

Source remediation committed after the report:

- `cognitive_memory.rs`: explicit shared lifetime for the two borrowed export cursor values.
- `agent_execution.rs` / `compiler_check.rs`: split the authenticated HTTP handler from the shared compiler-check implementation. Agent execution now enters through the internal wrapper while retaining the same one-time `process.execute` grant consumption and execution audit; the public HTTP route still requires control-token authentication.
- `cross_system_ledger.rs`: map producer replay identity conflicts to the endpoint's HTTP 409 error type, while preserving the internal reconciliation helper's string-error contract.
- `embedding_pipeline.rs`: provide a conservative configured-budget fallback on non-Windows targets where the current RAM telemetry provider is not implemented.
- `IntelligenceWorkspace.tsx`: retain the typed lifecycle-event collection during memory export so the truncation counter can call `filter`.

**Validation state: remediation is committed but not yet re-run.** The previous OCI log is evidence of the pre-fix failure, not evidence that these fixes pass. The next full `./test.sh` run must confirm Backend Cargo Check, Backend Cargo Test, and Frontend Docker Build. The uploaded log also reported an untracked `update.sh` in the OCI working tree; it was not modified or removed by this remediation.


## One-shot OCI validation runner (2026-12-07)

The root `./test.sh` is now a full validation entry point by default. A plain invocation does not open an interactive menu and selects `CRAI_TEST_MODE=full`. It runs:

- Backend locked Cargo check with lockfile diagnosis/reproducibility verification, Rust formatting check, and all-target Rust tests.
- Asset Agent Rust formatting and all-target tests.
- Game E2E SDK Rust formatting and all-target conformance/host-runner tests.
- Asset Agent Python QA tests.
- OCI Docker Compose configuration validation.
- Frontend Docker production build, including ESLint and TypeScript/Vite production compilation.
- Repository Bash script syntax validation, PowerShell syntax validation when `pwsh` is installed, and `git diff --check HEAD`.

Use `CRAI_TEST_MODE=fast ./test.sh` only for an intentionally shortened development pass. The interactive selector is opt-in via `CRAI_TEST_INTERACTIVE=1 ./test.sh`.

The Asset Agent and Game E2E SDK packages currently do not commit package-local `Cargo.lock` files. The runner therefore reports this and runs those package tests without `--locked`; Cargo may generate local lockfiles during the run. Review those generated lockfiles before deciding whether to commit them.

OCI cannot execute Windows-only AppContainer, DPAPI, Windows process/Job Object, Blender desktop, or Windows runtime acceptance. PowerShell syntax validation is run only when `pwsh` is available; target-platform acceptance remains a separate Windows run using `backend/evaluation/Invoke-TwelveDomainAcceptance.ps1`. A passing OCI run is not a twelve-domain completion claim.

**Validation state:** runner and Dockerfile changes are committed; the expanded suite has not yet been executed against this revision. The next uploaded `OCI-TEST-LATEST.log` is the evidence source.

## OCI full-suite findings and remediation (2026-12-07)

The full run uploaded as commit `906c2180` tested source commit `52252e05` on Ubuntu 24.04.5 (2 vCPU, 952 MiB RAM, 4 GiB swap). Result: 5 PASS, 7 FAIL, 1 SKIP. Backend Cargo Check passed. Backend Cargo Test executed 905 tests: 893 passed, 10 failed, 2 ignored. Asset Agent Python QA (18 tests), Docker Compose validation, Bash syntax validation, and Git whitespace validation passed. PowerShell syntax was skipped because `pwsh` was unavailable.

Root causes identified from the log:

- Runtime admission SQLite DDL used literal backslash characters in normal Rust strings, causing SQLite `unrecognized token: "\\``. DDL is now expressed as multiline raw SQL strings.
- Policy producer namespace validation rejected `security.*` events even though global event ingestion requires evidence for security events. The policy producer now accepts its security audit namespace.
- The temporal graph test fixture unintentionally overlapped its third relation with the second and duplicated a conflicting interval. Fixture intervals were corrected to isolate the intended single conflict.
- A Knowledge build stale-lock recovery test assumed Windows process inspection on Linux. The process-recovery test is Windows-gated; a non-Windows test now verifies conservative refusal without deleting the lock.
- Asset Agent's top-level migration test incorrectly used `super::` outside a nested module. It now calls the crate-root helper directly.
- Game E2E SDK tests incorrectly required `ExitStatus::code()` to be populated after a Unix signal kill. They now assert the platform-specific contract: Unix signal termination has no numeric exit code; Windows returns a process termination code.
- Frontend `ProjectTracePanel` projection loading was invoked synchronously from an effect. It is now deferred and cancellable with `AbortController`, preventing stale requests from updating state after cleanup.
- Asset Agent's `reqwest` dependency now disables default TLS features and uses rustls only, avoiding unnecessary OpenSSL/native-TLS compilation on OCI.

The runner now has a full-mode normalization stage: it runs rustfmt for all three Rust packages, generates standalone package lockfiles, and publishes only formatter changes plus the two package lockfiles as a dedicated `[skip ci]` GitLab commit. It refuses to mix pre-existing tracked user edits into that commit, restores its local formatter diff after publication, and fast-forwards the checkout to the published master commit before testing.

**Validation state:** remediation and the self-publishing normalization stage are committed but have not yet been executed. The next `OCI-TEST-LATEST.log` must confirm all repaired tests, all three formatting checks, locked package tests, and the Frontend lint/build.

## OCI follow-up findings and fixes (2026-12-07)

The latest uploaded `OCI-TEST-LATEST.log` at this revision records a run started at `20261207_090248_UTC`, testing commit `8df1d861` on Ubuntu 24.04.5 (2 vCPU, approximately 952 MiB RAM, 4 GiB swap). Result: 10 PASS, 3 FAIL, 1 SKIP.

- Backend Cargo Check and Backend Rust Formatting passed.
- Backend Cargo Test ran 905 tests: 901 passed, 2 failed, 2 ignored. The two failures were the real-process Runtime Admission priority fixture and the cross-Backend SQLite admission release test.
- Asset Agent formatting and all-target tests passed (23 tests); Python QA passed (18 tests).
- Game E2E SDK formatting passed; its host-runner cancellation test failed because it required a numeric exit code after process cancellation on Unix.
- Docker Compose, Frontend Docker build, Bash syntax, and Git whitespace checks passed. PowerShell syntax was skipped because `pwsh` is unavailable on OCI.
- Formatting normalization correctly refused to mix pre-existing tracked working-tree modifications into its generated commit. This is a safety guard, not a formatter failure.

Remediation committed after that run:

- `27c36506`: the Runtime Admission `hold` child fixture no longer requires a release-file environment variable because its parent intentionally kills it to model process loss.
- `ba67ed62`: added an explicit awaited graceful lease-release path and used it in the shared-slot regression test. The test wait budget is five seconds to avoid treating transient low-resource scheduling delay as a product failure.
- `af521da5`: Game E2E cancellation assertions now follow the platform contract: Unix signal termination has no numeric `ExitStatus::code()`; Windows reports a termination code.

**Validation state:** these changes are committed to `master`, but have not yet been executed by the OCI runner. The 09:02 UTC log is pre-fix evidence. A new OCI `./test.sh` run after pulling the latest `master` is required before marking these regressions resolved.


## 2026-12-11 implementation and validation update

- GitHub master baseline: `9f1c948f4b0a1316149c2ebbf340fc1628863817` (before this follow-up batch).
- CI #213 passed Backend format/check/Clippy/tests/release build and Frontend lint/build.
- Added an HTTP-level Execution Trace authorization contract test. It verifies
  that a RetrievalRun linked to a QueryExecution in another project causes
  the owning project to be permission-checked before any trace data is returned.
- The test also verifies that denied responses do not contain QueryExecution
  or RetrievalRun records and that missing Parent IDs return HTTP 404.
- The local twelve-domain runner now aligns with the CI package checks:
  Backend check/Clippy/all-target tests, Asset Agent check/Clippy/tests, and
  Game E2E SDK check/Clippy/tests.
- CI now covers the Windows Asset Agent package and reusable Game E2E SDK,
  in addition to Backend and Frontend. The Windows job also runs repository-wide
  PowerShell syntax validation without executing workstation scripts.

This update does not certify the twelve domains as COMPLETE. The remaining
Windows/runtime/browser/Blender/Bevy/Knowledge/Cross-System acceptance gates
still require fresh target-workstation evidence. See
`docs/engineering/LOCAL_PC_WORK_CHECKLIST.txt` and
`docs/CRAI_WEB_LOCAL_VALIDATION_PLAN_2026-12-11.txt`.


## 2026-12-11 Windows script syntax gate finding

The new Windows CI parser gate scanned 62 PowerShell scripts and found one
pre-existing parser error in `scripts/Test-CraiBrowserE2E.ps1:76`: the CSS
selector for the Cross-system projection checkpoint used unescaped double
quotes inside a PowerShell double-quoted JavaScript expression. The fix
escapes those inner quotes with PowerShell backticks. The parser gate remains
enabled; it must pass before Windows Asset Agent checks proceed.


## 2026-12-11 CI #218 final result and local runner verdict correction

CI #218 passed on `1af715afaed37f06727843a1c6ccb998569dd344`:
- Backend: 1,017 passed, 0 failed, 2 ignored; two additional target tests passed.
- Windows Asset Agent: 33 passed, release build passed.
- Game E2E SDK: 12 and 5 tests passed.
- Frontend lint/build and repository-wide PowerShell syntax validation passed.

The home acceptance runner received a final report-integrity correction: the
new cargo check and Clippy stages are now included in the required command
set and the Backend, Asset Agent, and Game E2E SDK package PASS predicates.
The exact correction is validated by the next CI run.


## 2026-12-11 cross-domain hardening batch

The following source-level corrections are now committed to master. They
advance implementation and deterministic test coverage, but do not promote
any domain to Complete without the separate Windows/operator E2E evidence
defined above.

- **Domain 4, DAG Scheduler:** dispatch lease checks now use exclusive
  validity (expires_at > now) across the remaining Agent Execution
  checkpoint, stage, finalization, mutation, and recovery SQL paths. Exact
  expiry is covered by regression fixtures. The DAG recovery evaluation
  probe uses the same predicate.
- **Domain 6, Cognitive Memory / Knowledge Sync:** durable state transitions
  publish to memory only after persistence succeeds. Recovery rejects
  unknown schema versions, invalid job IDs, unsupported states, invalid
  stages, and unsupported pause reasons. Cleanup remains state-based rather
  than applying a destructive generic TTL.
- **Domain 7, Asset MCP:** idle heartbeat and active-job lease renewal are
  separate. Idle heartbeat updates Agent liveness only; a new job-scoped POST
  endpoint renews only the matching running job, owner, project, and
  unexpired 30-minute lease. The Agent now uses POST for its heartbeat calls.
  Revoked credentials or repeated active-heartbeat failures cancel the job
  future and release its Windows Job Object. Backend tests cover scoped
  renewal and exact stale expiry; Agent tests cover the POST request contract.
- **Domain 11, Unified UI:** Project Trace producer reconciliation accepts
  optional event type and SHA-256 expectations, shows missing and mismatched
  events separately, and preserves the existing ID-only request path.
- **Domain 12, Cross-System Intelligence:** ledger ingestion returns the
  payload fingerprint needed by producers for later reconciliation,
  including idempotent replay responses. Deterministic tests cover matching,
  mismatch, and ID-only reconciliation.
- **CI:** added a Windows Backend job for formatting, check, Clippy, all-target
  tests, and release build. This supplements the Linux Backend, Windows Asset
  Agent, Game E2E SDK, and Frontend jobs.

**Validation status for this batch:** CI #235 is running against code head
8567ac228f9ca333ca65ac697f524f3534f0b89e. Frontend lint/build, Game E2E SDK
format/check/Clippy/tests/release, and Asset Agent Windows
format/check/Clippy/tests/release have passed. Linux Backend format/check/
Clippy/tests have passed. Linux Backend release build and Windows Backend
tests/release were still running when this section was written. The final
workflow conclusion must be success before recording the batch as CI-verified.

**Still pending:** Windows Agent process restart/reconnect and desktop-session
recovery; Windows AppContainer/ACL and process-kill fault injection; real
Blender-to-GLB-to-Bevy execution; full browser approval/replay/artifact
navigation; producer-to-ledger E2E with a disposable project; longitudinal
Knowledge/Memory evaluation; and Runtime failover/soak/resource-pressure
acceptance. CRAI Runtime and Knowledge Sync were not started during this
repository work.

## 2026-12-11 disposable producer reconciliation E2E

- Added scripts/Test-CraiCrossSystemLedgerE2E.ps1. It appends exactly two
  immutable UI-namespace test events to a disposable Project, links the child
  to the parent through causation_id, verifies identical replay returns the
  original event ID and payload fingerprint, verifies conflicting reuse
  returns HTTP 409, performs strong event-type and payload-SHA reconciliation,
  checks mismatch detection, reads the causal trace, and verifies the full
  ledger hash chain.
- The script refuses to run without -ConfirmDisposableProject; the test
  events remain in the selected Project because the ledger is append-only.
- Invoke-TwelveDomainAcceptance.ps1 -Full now runs this E2E before the
  browser trace E2E so the browser has actual cross-system events to inspect.
  The full mode reuses the explicitly confirmed disposable WorkspaceProjectId;
  it never targets an arbitrary live Project by default.
- Browser E2E now submits structured expected_events JSON with event_type
  when the trace exposes it. ID-only reconciliation remains a compatibility
  fallback, but the stronger integrity check is reported as skipped and makes
  the browser result inconclusive when no event type is available.
- The acceptance runner now requires TraceProjectId for standalone browser
  E2E. Full mode defaults it to the explicitly supplied disposable
  WorkspaceProjectId; a browser mount-only pass can no longer be mistaken
  for Project Trace acceptance.
- This is an executable acceptance path, not an executed Windows/operator
  result. Do not mark Domain 12 complete until the script passes against the
  target Windows Backend and a disposable Project, and real producer adapters
  have been covered.

## Trace-to-Asset-Studio navigation

- The read-only browser E2E exercises the Asset Studio route only when
  -AllowBrowserRuntimeProfileSwitch is explicitly passed through the unified
  runner as -AllowBrowserRuntimeProfileSwitch. The test waits for profile
  transitions and restores the original workspace/profile; without the opt-in
  the Asset Studio route is reported as skipped and the browser result remains
  PARTIAL.

- Project Trace asset_job events now include asset_project_id from the
  authoritative asset_jobs row.
- Each asset_job trace card exposes an explicit Asset Studio navigation
  action. The app switches to Asset Studio and scrolls to the exact Asset
  Project and Job row, not merely the generic Asset Studio landing page.
- Browser E2E checks the trace event action and verifies that the exact
  data-asset-project-id and data-asset-job-id are present after navigation.
- This E2E requires the disposable Asset Project's target_project_id to be
  the same as the disposable Workspace Project used for Project Trace.
  Otherwise no linked asset_job event is expected and the browser reports
  the navigation check as skipped/inconclusive.

## Read-only Knowledge retrieval evaluation

- Added backend/evaluation/Invoke-KnowledgeRetrievalEvaluation.ps1. It reads
  operator-supplied JSONL cases and calls POST /api/knowledge/search without
  starting Knowledge Sync or mutating the index.
- Each case can specify query, top_k, expected_source_paths, and expected_terms.
  Repeated rounds calculate precision@k, source-path recall when labels are
  supplied, MRR, evidence provenance validity, duplicate chunk IDs, index
  count stability, and exact top-k chunk stability.
- Invoke-TwelveDomainAcceptance.ps1 can run it with
  -RunKnowledgeRetrievalEvaluation -KnowledgeEvaluationCasesFile <path>.
  The report records case-level metrics and configured thresholds.
- Dataset line format (one JSON object per line):
  {"case_id":"rust-ownership","query":"How does the project handle owned event payloads?","expected_source_paths":["backend/src/agent_execution.rs"],"expected_terms":["owned"],"top_k":5}
- This is a repeatability/quality probe over the current index, not a
  longitudinal Cognitive Memory retention certificate. Memory promotion,
  contradiction-safe merge, deletion/rebuild, interrupted Sync and resume
  must still be evaluated across operator-controlled sessions and snapshots.

## Longitudinal Cognitive Memory snapshot evaluation

- Added backend/evaluation/Invoke-CognitiveMemorySnapshotEvaluation.ps1.
  It uses the authenticated source-of-truth export and memory hierarchy API
  to capture a privacy-preserving metadata snapshot.
- The snapshot stores experience IDs, categories, created timestamps,
  verification/lifecycle metadata, deletion audit IDs, tier/relation counts,
  and a profile SHA-256 fingerprint. It does not copy experience situation,
  decision, rationale, outcome, tags, profile content, or lifecycle evidence.
- First run (create a baseline):
  .\backend\evaluation\Invoke-CognitiveMemorySnapshotEvaluation.ps1 -CreateBaselineOnly -OutputPath .\artifacts\cognitive-memory-baseline.json
- Later comparison:
  .\backend\evaluation\Invoke-CognitiveMemorySnapshotEvaluation.ps1 -BaselineSnapshot .\artifacts\cognitive-memory-baseline.json -OutputPath .\artifacts\cognitive-memory-current.json
- Set CRAI_CONTROL_TOKEN in the process environment. Never pass the token
  as a command-line argument or store it in the snapshot.
- Optional acceptance integration:
  -RunCognitiveMemorySnapshotEvaluation -CognitiveMemoryBaselineSnapshot <path>.
- Capture a snapshot after each operator-controlled Sync/resume cycle and
  preserve the associated run ID separately. The script is read-only and
  does not start Sync, consolidate, promote, or delete memories.
- It fails closed for unexpected missing experiences, invalid projection
  coverage, orphan nodes/relations, truncated lifecycle history, or
  truncated deletion audit. The hierarchy API now supports bounded offset
  pagination for memory nodes, category clusters, and relations; the snapshot
  evaluator collects all pages and verifies completeness against server totals.
  This remains source-level coverage until the Windows operator runs the
  evaluator across controlled Sync/resume snapshots.
- This is one longitudinal evidence primitive, not a full Cognitive Memory
  certificate. Contradiction-safe merge and repeated-session semantic quality
  still require controlled operator scenarios.

## Human-adjudicated Agent arbitration evaluation

- The arbitration quality API now returns the newest bounded disagreement
  examples with run_id, finding_id, caller-asserted labeler_id, expected and
  actual decisions, rationale, evidence references, and timestamp. It reports
  both disagreement-example truncation and total label-row truncation.
- Added backend/evaluation/Invoke-AgentArbitrationEvaluation.ps1. It reports
  the synthetic benchmark, persisted Developer arbitration history, and
  project-scoped human label agreement/disagreement summary.
- A JSONL label contains run_id, finding_id, expected_decision, labeler_id,
  rationale, and optional evidence_refs. Decisions are accept, reject, defer.
- Submitting labels is an append-only write and requires both
  -SubmitHumanLabels and -ConfirmHumanLabels. The script never submits labels
  merely because a file was supplied.
- Run the read-only report with CRAI_CONTROL_TOKEN in the process environment:
  .\backend\evaluation\Invoke-AgentArbitrationEvaluation.ps1 -ProjectId <project-id> -OutputPath .\artifacts\agent-arbitration-evaluation.json
- The report requires at least ten persisted labels to return PASS. It is an
  adjudication/disagreement report, not a calibrated model-quality score.
  Labeler identity is caller-asserted and must be governed by the operator.
- Reports include human rationale and evidence references. Protect them as
  project data; tokens are never written to reports.
- Invoke-TwelveDomainAcceptance.ps1 can include the read-only report with
  -RunAgentArbitrationEvaluation and -ArbitrationProjectId pointing to a Project
  that contains persisted Developer arbitration runs.
