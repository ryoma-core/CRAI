# Engineering Intelligence Expansion: Features 6-10

Status: implementation foundation committed; local compilation and runtime verification are still required.

## 6. Resource Intelligence: Monitoring, Diagnosis, Orchestration

The existing project resource policy and telemetry ingest have been expanded into a three-layer Resource Intelligence loop.

- **Monitoring:** host CPU/RAM, GPU utilization and VRAM, disk throughput/queue/latency, network throughput/link utilization, selected CRAI/LLM process CPU/RAM, active Agent dispatches, and LLM admission queue/in-flight metrics.
- **Bottleneck Detection:** correlated rule-based hypotheses for CPU saturation, host memory pressure, GPU VRAM/compute pressure, disk I/O contention, LLM queue congestion, and suspected network/remote-runtime path pressure. Missing metrics remain unknown; a single unrelated utilization spike is not treated as causal proof.
- **Resource Orchestration:** warning/critical pressure reduces DAG dispatch capacity and applies a short-lived adaptive LLM admission limit. Existing in-flight LLM requests are not terminated.
- Resource pressure is host-wide for LLM admission. When Backend instances share the Agent SQLite admission store, each instance reads the worst fresh diagnosis across projects before claiming a distributed runtime lease.
- Samples older than 120 seconds (or more than 30 seconds in the future) are stale. Sample retention remains bounded to seven days and 1,000 samples per project.
- The Windows collector reads CIM performance counters and optional NVIDIA data via `nvidia-smi`. Agent running count is derived server-side from durable dispatch rows.
- Runtime lease duration is not misrepresented as pure inference latency. Actual inference latency and tokens/second remain optional provider metrics.
- Automatic actions are limited to admission/concurrency. Process termination, model unload, context rewriting, and GPU offload changes remain operator recommendations.

Endpoints:
- GET/PUT `/api/projects/{project_id}/resource-policy`
- GET/POST `/api/projects/{project_id}/resource-samples` (latest 300 history samples / authenticated ingest)
- GET `/api/projects/{project_id}/resource-status`

Windows PowerShell:

```powershell
$env:CRAI_CONTROL_TOKEN = "<32-256-character-control-token>"
.\scripts\Collect-CRAIResourceTelemetry.ps1 -ProjectId "<project-id>" -ApiBaseUrl "http://127.0.0.1:8080" -IntervalSeconds 15
```

Use `-Once` for one sample. Use `-ProcessNames @('CRAI-Backend','llama-server')` to tune process attribution. Unsupported metrics are submitted as NULL, never as fabricated zeroes.

Linux / OCI host collector (Python standard library only):

```bash
export CRAI_CONTROL_TOKEN='<control-token>'
python3 scripts/Collect-CRAIResourceTelemetry-Linux.py --project-id '<project-id>' --api-base-url 'http://127.0.0.1:8080' --interval-seconds 15
```

Use `--once` for a one-shot sample. Run on the OCI host to observe host `/proc` and `/sys`, not a container's restricted namespace. See `docs/engineering/RESOURCE_INTELLIGENCE.md` for the full OCI collector and acceptance instructions.

The status response includes the latest telemetry, freshness, bottleneck diagnosis, recommended actions, actually applied DAG/LLM admission actions, and RuntimeManager admission state. See `docs/engineering/RESOURCE_INTELLIGENCE.md` for diagnosis thresholds and Windows/OCI acceptance steps.

## 7. Acceptance-to-Test Traceability

Task acceptance criteria can now be linked to explicit test references.

- Every mapping is task- and project-scoped.
- \`pending\`, \`passed\`, \`failed\`, and \`stale\` are explicit states.
- Compiler-check evidence is produced by the bounded \`cargo check --locked --message-format=json\` runner.
- \`cargo_test\` evidence is produced by the bounded full-suite runner \`cargo test --locked --all-targets --no-fail-fast\`. \`integration_test\` mappings may select one Cargo integration-test target using the exact form \`cargo test --locked --test <target> --no-fail-fast\`; target names are restricted to 1-64 ASCII letters, digits, underscores, or hyphens and are passed as discrete process arguments.
- Both runners require a one-time, project-scoped \`process.execute\` grant and enforce process-tree termination, timeout, output caps, and audit persistence.
- A run only passes when its terminal status is \`succeeded\`, exit code is zero, it was neither timed out nor output-limited, and it started after the latest applied patch.
- Completed Cargo check/test executions are automatically attached to every matching task-scoped non-manual acceptance mapping. Freshness is evaluated independently per task; stale mappings remain `stale`, and failed executions remain `failed`.
- Manual mappings can be attested through a separate endpoint protected by `CRAI_CONTROL_TOKEN`; the attestation records the operator note, evidence reference, server timestamp, and pass/fail result. Manual evidence must be recorded after the latest applied patch.

Endpoints:
- POST/GET \`/api/projects/{project_id}/tasks/{task_id}/acceptance-links\`
- POST \`/api/projects/{project_id}/checks\` with no command (Cargo check) or the exact \`cargo test --locked --all-targets --no-fail-fast\` command
- POST \`/api/projects/{project_id}/tasks/{task_id}/acceptance-links/{link_id}/evidence\` with the resulting \`check_id\`
- POST \`/api/projects/{project_id}/tasks/{task_id}/acceptance-links/{link_id}/manual-evidence\` with \`CRAI_CONTROL_TOKEN\` and an explicit manual pass/fail attestation

## 8. Independent Completion Judge

The first judge is deterministic and model-independent. It evaluates the stopped Agent Run against:
- mapped acceptance-test statuses,
- an evidence-consistent independent post-change review,
- successful controlled executable verification.

Verdicts:
- \`approve\`: all three evidence groups are present and pass.
- \`reject\`: a mapped acceptance test or controlled verification failed.
- \`defer\`: evidence is missing, incomplete, or not sufficiently fresh.

Endpoint:
- POST \`/api/projects/{project_id}/agent-runs/{run_id}/completion-judgement\`

The deterministic judgement is recorded in the Agent Run finalization transaction. For every run with one or more task-dispatch records, `approve` is required for completion: `reject` marks the run failed, while `defer` (including missing acceptance mappings) moves it to `awaiting_user_verification`. If a judgement cannot be produced for a dispatched run, finalization fails closed. Only runs with no task-dispatch records retain the advisory legacy path. The API can also recompute a judgement for a stopped run. For a run in `awaiting_user_verification`, an explicit recomputation that returns `approve` transitions the run and eligible dispatched tasks to `completed`; `reject` transitions them to `failed`, while `defer` leaves the run waiting. Approval additionally requires the review record to attest `independent_runtime_consultation=true` and `write_actions_allowed=false`. Controlled verification is accepted only when its `check_id` resolves to a successful `compiler_checks` row attached to the same run through `agent_run_verification_checks`, and the check postdates the latest applied patch for the run's dispatched tasks; a JSON `passed=true` claim alone is insufficient. The independent review must also be sequenced after the latest applied Patch Batch and carry a server-generated review timestamp later than that batch; failed exit codes, timeouts, or output-limited verification are rejected rather than treated as missing evidence.

## 9. Experience Memory Evaluation and Lifecycle

Lifecycle transitions are append-only events:
- \`active\`: eligible for memory retrieval.
- \`quarantined\`: retained but excluded from retrieval.
- \`archived\`: retained but excluded from retrieval.

The deterministic evaluator promotes only independently verified success with sufficient confidence. Failure experiences remain active as anti-patterns. Unverified success claims are quarantined. Old, low-confidence, unknown outcomes may be archived. A per-experience evaluation cursor bounds scans and schedules reevaluation no more than once per 24 hours; a new lifecycle event is appended only when the policy state changes.

Endpoints:
- POST \`/api/cognitive/experiences/{experience_id}/lifecycle\` evaluates and records a policy decision.
- GET \`/api/cognitive/experiences/{experience_id}/lifecycle\` returns the latest lifecycle state.
- PUT on the same route allows an explicit audited lifecycle transition.

No automatic deletion is performed. Memory consolidation uses stable keyset pagination ordered by created_at DESC,id DESC. Requests may supply both after_created_at and after_id from the previous response's next_cursor; the pair is validated together and bounded. The response includes has_more and a cursor only when another page exists. This prevents repeated calls from continually rebuilding only the newest page and allows large experience stores to be consolidated in bounded batches. A composite index supports the cursor order. Both experience listing and memory-context construction exclude the latest \`quarantined\` or \`archived\` state. Explicit per-record deletion requires `CRAI_CONTROL_TOKEN`; its category and prior lifecycle-event count are written to an append-only global deletion audit before the transaction commits.

## 10. Engineering Observability and Fault-Injection Harness

Structured project events can be recorded and queried:
- POST/GET \`/api/projects/{project_id}/engineering-events\`

The DAG dispatch path emits resource-capacity decisions automatically. Agent runtime requests record start/completion/failure events; Multi-Agent handoffs, automatic Acceptance Evidence attachment, and deterministic Completion Judge decisions are also recorded transactionally in the project observability stream.

Fault injection is allowlisted and isolated:
- POST \`/api/projects/{project_id}/fault-injection/plans\` creates a plan.
- POST \`/api/projects/{project_id}/fault-injection/plans/{plan_id}/run\` runs a deterministic in-memory fixture.

Supported scenarios:
- \`worker_crash_before_commit\`
- \`lease_expiry_during_execution\`
- \`duplicate_message_delivery\`
- \`stale_evidence_after_patch\`
- \`memory_verification_mismatch\`
- \`repair_lineage_delete_rejected\`

Execution is disabled unless `CRAI_FAULT_INJECTION_ENABLED=1` is set. The runtime runner uses isolated in-memory SQLite fixtures for transactional rollback, lease fencing, duplicate delivery, stale verification, and memory-provenance checks; it does not kill production workers, rewrite project leases, or mutate project files.

A separate test-only process-crash regression test launches a child test process, terminates it while a temporary SQLite transaction is uncommitted, reopens the database in the parent process, and asserts that the uncommitted row is absent. It only uses a uniquely named temporary database.

## Local verification checklist

Run from the repository root:

\`\`\`powershell
cargo fmt --manifest-path backend/Cargo.toml -- --check
cargo check --manifest-path backend/Cargo.toml --all-targets
cargo test --manifest-path backend/Cargo.toml --all-targets
\`\`\`

Then verify the new runtime flows against a disposable project:
1. Configure a resource policy and submit normal, pressured, critical, and stale telemetry samples.
2. Confirm the DAG claim response reports the expected resource cap and that dispatch telemetry appears in engineering events.
3. Create a task acceptance mapping, attach a successful and failed compiler check, and inspect the link status.
4. Run the completion judge on a stopped Agent Run with complete, failed, and incomplete evidence.
5. Evaluate an experience and verify that quarantined/archived memories no longer appear in list/context retrieval.
6. Create and run each allowlisted fault-injection scenario with the local-only environment flag enabled. The `backend/tests/fault_recovery.rs` integration test separately verifies real process termination and SQLite recovery.

## Local resource collectors

Windows PowerShell: `scripts/Collect-CRAIResourceTelemetry.ps1 -ProjectId <id> -ApiBaseUrl http://127.0.0.1:8080`.


The collector submits CPU, RAM, free-memory, and optional NVIDIA GPU-memory samples. Each request must include the `x-crai-control-token` header matching the server's `CRAI_CONTROL_TOKEN`. The project must also have a reusable (not one-time) project-scoped `workspace.write` grant. The control token is a shared secret: keep it out of source control and process logs, and keep the CRAI API bound to a trusted interface.

## Remaining verification and scope boundaries

- Integration-test mappings support per-binary target selection through the bounded Cargo allowlist. The runner still executes project build scripts, proc-macros, and selected test code under the configured process limits; use only trusted project workspaces and explicit one-time execution grants.
- Manual evidence is an explicit, control-token-gated operator attestation. It is audited and freshness-checked, but it is not machine-verifiable test output.
- Experience lifecycle evaluation is a deterministic, explainable policy baseline, not a learned quality model. Experience records are evaluated in bounded batches at startup and before memory retrieval, with per-record 24-hour reevaluation cursors; unevaluated records default to quarantine.
- API fault-injection scenarios use isolated fixtures and assert database-backed invariants. The process-level regression test verifies SQLite rollback after abrupt worker termination, but scheduler lease recovery and full CRAI worker restart still require end-to-end verification. Agent runtime observability now covers model-request start, success, HTTP failure, and transport failure paths; failures writing telemetry are logged and do not fail the model request.
- Local `cargo fmt`, `cargo check`, `cargo test`, and runtime integration checks are still required before declaring the implementation verified.
