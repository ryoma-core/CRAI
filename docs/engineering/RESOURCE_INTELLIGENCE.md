# CRAI Resource Intelligence

Status: first integrated implementation committed; Windows collection, Rust tests, and OCI multi-instance behavior still require runtime acceptance.

## Goal

Resource Intelligence closes the loop between telemetry, bottleneck diagnosis, and safe orchestration:

1. **Monitoring** records host, process, Agent, and LLM admission signals.
2. **Detection** correlates multiple signals and emits explainable bottleneck hypotheses.
3. **Orchestration** applies reversible admission/concurrency controls and records what was actually changed.

A high utilization percentage alone is not considered proof of a bottleneck. Diagnosis rules require corroborating signals where possible. Missing metrics remain unknown rather than being coerced to zero.

## Telemetry model

The existing `engineering_resource_samples` table was extended additively. Existing samples remain intact; unavailable new fields are NULL.

| Domain | Signals |
|---|---|
| CPU | Host CPU utilization, selected CRAI/LLM process CPU |
| RAM | Host memory utilization/free MiB, selected process working set |
| GPU | GPU utilization, VRAM used/total/free percentage |
| Disk | Read/write MiB/s, queue length, average transfer latency |
| Network | RX/TX MiB/s and estimated link utilization |
| Agent | Active dispatches counted server-side, optional running/queued worker counts |
| LLM | Runtime in-flight admissions, local queue waiters, queue wait duration, runtime lease duration, TTFT, inference latency, tokens/second |
| Agent attribution | Optional per-Agent CPU percentage, resident memory MiB, and VRAM MiB in the agent_attribution object. Missing attribution remains NULL; host/process aggregates are never copied into per-Agent fields. |

The Windows collector uses CIM performance classes and `nvidia-smi`; the Linux/OCI collector uses `/proc`, `/sys`, and optional `nvidia-smi`. GPU values are device-wide and may include unrelated processes. Process CPU/RAM is an aggregate over the configured process names; it is not a per-Agent attribution model.

The Backend derives active Agent dispatch count from its durable dispatch table and planned-task backlog from `project_tasks` when the collector omits them. Planned tasks can include work blocked on dependencies, so this is backlog depth, not an exact count of immediately runnable tasks. LLM admission metrics come from RuntimeManager. `llm_lease_duration_ms` measures the lifetime of the runtime admission lease, not pure model inference latency. The interactive non-streaming chat path records end-to-end request latency and, when llama.cpp supplies its timings extension, prompt-plus-generation inference latency and generation tokens/second. Its TTFT remains NULL because a non-streaming response does not provide a reliable first-token timestamp. Explicit `stream: true` requests measure TTFT from the first non-empty content delta; cancelled streams persist elapsed request latency and TTFT when already observed. No TTFT value is inferred from total request duration. Per-Agent CPU/RAM/VRAM attribution remains optional until a collector can measure each Agent's actual resource ownership; aggregate Backend process metrics are not copied into per-Agent records.

## Bottleneck diagnosis rules v1

The rules produce `normal`, `partial`, `warning`, or `critical`, a list of bottleneck hypotheses, evidence values, unknown domains, and recommended actions. `partial` means no bottleneck was found in the available signals but one or more telemetry domains are unavailable. A partial sample does not clear a previous known warning/critical state; that state expires after its 120-second freshness window unless a complete normal diagnosis arrives. Partial telemetry does not refresh the previous pressure TTL, and a normal sample from an unrelated project cannot extend another project's pressure window. The emitted `confidence` is a heuristic policy score, not a calibrated probability.

### Hysteresis and admission cooldown

Warning/critical findings use separate release thresholds so a single borderline sample does not immediately clear an active bottleneck. The release thresholds are intentionally lower than entry thresholds (for example CPU pressure enters at 90% host / 80% selected process and remains active until below 85% / 75%; VRAM enters at 90% and releases below 85%). Missing corroborating metrics do not clear a previously known finding. The previous diagnosis is considered only while its sample is within the 120-second freshness window.

RuntimeManager applies escalation immediately. De-escalation from critical to warning or warning to normal is held for 30 seconds after the last severity transition. The adaptive cap is refreshed while telemetry remains fresh and returns to the configured maximum after its 120-second TTL expires. Reapplying the same cap does not count as a policy transition.

| Diagnosis | Correlated signals | Recommended response |
|---|---|---|
| CPU saturation | Host CPU >= 90% or selected CRAI process CPU >= 80%, with Agent dispatches, planned-task backlog, or LLM requests in flight (critical at host >= 97% or process >= 95%) | Reduce DAG dispatch concurrency |
| Host memory pressure | RAM >= 92% or free RAM < 1 GiB; critical at >= 97% or < 512 MiB | Defer memory-intensive work and reduce batch sizes |
| GPU VRAM pressure | VRAM >= 90%; critical at >= 97% | Serialize GPU work; operator may reduce context or offload |
| GPU compute saturation | GPU utilization >= 95% while LLM work is in flight/queued | Reduce new LLM admissions |
| Disk I/O contention | Disk queue >= 4 and average transfer latency >= 25 ms; critical at queue >= 8 and latency >= 50 ms | Throttle indexing and asset I/O |
| LLM queue congestion | Queue depth > 0 and observed admission queue wait >= 1 s; critical at >= 4 waiters and >= 5 s | Reduce new LLM admissions |
| Network/remote path pressure suspected | Link utilization >= 85% and runtime lease duration >= 3 s | Reduce remote-runtime concurrency and apply backoff |

Network diagnosis is intentionally labelled *suspected*: high network utilization plus a long runtime lease does not prove network causality. A separate measured endpoint RTT or request-level remote inference duration is needed to isolate the network from model service time.

## Orchestration v1

### DAG dispatch

The existing project resource policy still enforces its configured CPU/RAM/VRAM thresholds and maximum parallelism. The new diagnosis adds a second safety cap:

- `critical`: one new DAG dispatch at a time.
- `warning`: halve the current dispatch capacity, rounded up.
- `normal`: use the configured policy capacity.
- Missing/stale samples do not grant extra capacity; the configured policy cap remains authoritative.
- Samples older than 120 seconds are stale.

### LLM admission

RuntimeManager now has a short-lived adaptive admission limit:

- `critical`: one new LLM request admission.
- `warning`: at most half the configured `CRAI_RUNTIME_MAX_IN_FLIGHT`, rounded up.
- `normal`: restore the configured limit.
- Existing in-flight requests are never killed. The policy gates new admissions and expires after 120 seconds unless refreshed.
- When Backend instances share the admission SQLite database, each admission also checks the worst fresh diagnosis across projects before claiming a distributed lease. This prevents one process's low-pressure local state from overriding another process's critical host sample.
- Runtime status exposes configured/adaptive capacity, active requests, queued local waiters, last queue wait, and last lease duration.

The runtime admission scope is reported explicitly. Without the shared SQLite admission store, the adaptive LLM limit is process-local and cannot guarantee a cluster-wide cap.

### Asset workload admission

- The Backend grants at most one fresh running Asset Job globally across paired workers.
- New Asset leases are deferred during fresh warning/critical CPU, host-memory, VRAM, or GPU-compute pressure.
- The running Asset Job row is the existing durable slot record; no schema migration or new database table is required.
- Agent heartbeats refresh the running-job timestamp. A crashed worker stops occupying the slot after the existing 30-minute stale-lease window.
- Stable Fast 3D defaults to one full active request, covering body read, image preprocessing, GPU inference, and export. Additional requests receive HTTP 503 with Retry-After; HTTP handler threads are independently bounded.
- Existing work is not killed or preempted. The scheduler only controls new admissions.

### Actions intentionally not automatic

The system does not kill processes, unload models, rewrite context length, change GPU offload layers, or modify Job Object quotas automatically. Those operations need a separate verified action protocol with preflight, rollback, and operator policy. For now they are recommendations, not claimed executions.

## API

- `POST /api/projects/{project_id}/resource-samples`: authenticated telemetry ingest.
- `GET /api/projects/{project_id}/resource-samples`: latest 300 samples in chronological order for trend inspection.
- `GET /api/projects/{project_id}/resource-status`: latest metrics, freshness, diagnosis, recommended parallelism, actual applied actions, and RuntimeManager admission state.
- `GET/PUT /api/projects/{project_id}/resource-policy`: project dispatch limits.
- `GET /api/projects/{project_id}/resource-status` and `GET /api/projects/{project_id}/resource-samples` power the Intelligence Workspace Resource Intelligence dashboard.

The resource status also returns the latest per-project LLM request telemetry. The interactive chat path records request latency and consumes llama.cpp timing metadata for inference latency and tokens/second when available. Non-streaming requests leave TTFT unknown; explicit `stream: true` requests record TTFT from the first non-empty content delta. The sample contract accepts optional llm_ttft_ms and agent_attribution. The latter is an object keyed by Agent identity, with optional cpu_percent, memory_mb, and vram_mb values. These fields remain NULL until a collector can measure each Agent's actual resource ownership. The Windows/Linux host collectors currently report host and selected-process aggregates; they do not claim per-Agent attribution.

The sample endpoint remains protected by `CRAI_CONTROL_TOKEN` and the project `workspace.write` grant. Status requires `workspace.read`. Severity or bottleneck-component transitions are appended to `engineering_observability_events` as `resource_intelligence/bottleneck_state_changed` events.

## Windows collector

Run from the repository root:

```powershell
$env:CRAI_CONTROL_TOKEN = '<control-token>'
.\scripts\Collect-CRAIResourceTelemetry.ps1 -ProjectId '<project-id>' -ApiBaseUrl 'http://127.0.0.1:8080' -IntervalSeconds 15
```

Use `-Once` for one sample. `-ProcessNames` can override the default process list:

```powershell
.\scripts\Collect-CRAIResourceTelemetry.ps1 -ProjectId '<project-id>' -ProcessNames @('CRAI-Backend','llama-server') -Once
```

The Windows collector requires the CIM performance providers and optionally `nvidia-smi.exe`. Unsupported metrics are submitted as NULL. Do not commit the control token or write it to logs.

### Windows collector lifecycle

Use the lifecycle manager to start, inspect, and stop the hidden collector process without manually managing a PowerShell window:

```powershell
$env:CRAI_CONTROL_TOKEN = '<control-token>'
.\scripts\Manage-CRAIResourceCollector.ps1 -Action Start -ProjectId '<project-id>'
.\scripts\Manage-CRAIResourceCollector.ps1 -Action Status
.\scripts\Manage-CRAIResourceCollector.ps1 -Action Stop
```

To start it automatically at the current Windows user's interactive logon:

```powershell
.\scripts\Manage-CRAIResourceCollector.ps1 -Action InstallLogonTask -ProjectId '<project-id>'
```

Remove the logon task with `-Action UninstallLogonTask`. The task runs as the current interactive user and reads `CRAI_CONTROL_TOKEN` from that user's environment; the token is not written to the task definition, PID state file, or collector command line. Configure the token as a user environment variable if the scheduled task must access it after logon. The manager stores only PID/project metadata under `%LOCALAPPDATA%\\CRAI\\state` and stdout/stderr logs under `%LOCALAPPDATA%\\CRAI\\logs`. The collector retries transient sampling or HTTP ingest failures at the configured interval.

## Linux / OCI collector

Requires Python 3.10+. Run on the OCI host where possible, so the sample represents host resources rather than a container's restricted view:

```bash
export CRAI_CONTROL_TOKEN='<control-token>'
python3 scripts/Collect-CRAIResourceTelemetry-Linux.py --project-id '<project-id>' --api-base-url 'http://127.0.0.1:8080' --interval-seconds 15
```

Use `--once` for a single sample and `--process-names crai-backend llama-server blender` to adjust process attribution. It uses only Python's standard library. When run inside a container, `/proc` and `/sys` reflect that container unless the host namespaces/filesystems are deliberately exposed. Do not grant broad host access to a telemetry container merely for convenience.

## Synthetic orchestration smoke test

The control-plane rules can be tested without creating real CPU/GPU load. This writes synthetic samples and temporarily changes host-wide LLM admission limits, so run it only against an isolated development/staging Backend:

```powershell
$env:CRAI_CONTROL_TOKEN = '<control-token>'
$env:CRAI_RESOURCE_FAULT_TEST_ACK = 'I_UNDERSTAND_SYNTHETIC_RESOURCE_PRESSURE_WILL_CHANGE_ADMISSION_LIMITS'
.\scripts\Test-CRAIResourceOrchestration.ps1 -ProjectId '<project-id>' -ApiBaseUrl 'http://127.0.0.1:8080'
```

The script refuses to run if another project already has known host pressure. It injects a synthetic VRAM warning, then critical pressure, checks DAG and LLM admission caps, and submits a complete normal sample in a `finally` block. This verifies policy wiring only; it does not prove that real hardware counters or model throughput are accurate.

## Acceptance

1. Start the collector and confirm fresh CPU/RAM/GPU/disk/network/process samples; use the bounded history endpoint to inspect trends.
2. Generate CPU pressure while Agent tasks are queued; verify `cpu_saturation` and lower DAG dispatch capacity.
3. Generate LLM admission contention; verify queue depth/wait and lower adaptive LLM capacity. Confirm in-flight requests finish and new admissions wait.
4. Exercise high VRAM, disk queue/latency, and network utilization with corroborating signals. Verify the classifier does not diagnose from a single unrelated counter.
5. Stop the collector for more than 120 seconds; verify status becomes stale/unknown and adaptive limits expire back to configured values.
6. Run two Backend instances sharing the same Agent DB; submit a critical sample through one instance and verify the other instance observes the shared pressure before distributed admission.
7. Inspect `GET /api/projects/{project_id}/resource-status` and engineering observability logs; verify recommended actions are distinguished from actually applied actions.

No local Windows or OCI runtime acceptance has been executed in this implementation increment. Do not treat these features as verified until the above tests pass.
