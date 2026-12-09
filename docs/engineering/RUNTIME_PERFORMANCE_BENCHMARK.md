# CRAI Runtime Performance Benchmark

This Windows PowerShell runner measures a configured llama.cpp-compatible OpenAI endpoint. It complements the runtime budget estimate and the host resource telemetry collector; it does not replace either.

## Run

Create a UTF-8 text file with one representative Korean or technical query per line. Lines beginning with # and blank lines are ignored. The raw query text and generated responses are not stored in the report.

~~~powershell
$env:CRAI_TEXT_MODEL_ID = 'your-exact-model-id'
.\scripts\Measure-CraiRuntimePerformance.ps1 -RuntimeBaseUrl 'http://127.0.0.1:8081' -ModelId $env:CRAI_TEXT_MODEL_ID -QueriesFile '.\runtime-queries.txt' -WarmupRequests 3 -Requests 60 -MaxTokens 256 -OutputPath '.\artifacts\runtime-performance.json'
~~~

Optional -RuntimeProcessId records the selected process Working Set before and after the run. The script first verifies that the exact model ID appears in GET /v1/models.

## Concurrent soak

The sequential benchmark above is the baseline. For sustained concurrent pressure, use the Windows PowerShell runspace-based soak runner:

~~~powershell
.\scripts\Measure-CraiRuntimeSoak.ps1 -RuntimeBaseUrl 'http://127.0.0.1:8081' -ModelId $env:CRAI_TEXT_MODEL_ID -QueriesFile '.\runtime-queries.txt' -Concurrency 4 -DurationSeconds 300 -MaxTokens 128 -OutputPath '.\artifacts\runtime-soak.json'
~~~

The soak runner verifies the exact model ID, drives a bounded number of concurrent workers for the requested duration, samples device VRAM/utilization once per second, records available per-process compute memory, and reports p50/p95/p99 latency, throughput, token usage, errors, and the full bounded request sample. It also samples host CPU, physical-memory headroom, disk queue/latency every two seconds, and optional runtime-process Working Set; these host counters are system-wide rather than CRAI-exclusive. Optional `-RuntimeProcessId` captures the runtime process Working Set. Optional `-ApiKey` sends a Bearer token but never writes it to the report.

This is a direct llama.cpp-compatible endpoint load test. It does not exercise CRAI Backend's SQLite admission path or simulate primary/failover transitions. Use the RuntimeManager failover tests and a separate Backend-level workload for those acceptance gates. A passing soak report is workload evidence for the exact endpoint/model/machine combination, not proof of production AppContainer isolation.

## Runtime failover transition test

This test observes RuntimeManager's failover activation and primary recovery. It never kills or reconfigures a process. Start the monitor, manually stop or isolate the primary runtime when prompted, then restore it after fallback activation:

~~~powershell
.\\scripts\\Test-CraiRuntimeFailover.ps1 -BackendBaseUrl 'http://127.0.0.1:1869' -TransitionTimeoutSeconds 180 -OutputPath '.\\artifacts\\runtime-failover.json'
~~~

The test requires a configured fallback URL/model and begins from the primary state by default. It records timestamped runtime/model transitions. It is an operator-assisted state-transition check, not proof of request continuity; combine it with a concurrent request soak and inspect errors, latency, and active model identity during the transition.

## Report

The JSON report contains:
- successful/failed requests and error rate;
- p50/p95/p99/min/max request latency;
- sequential request throughput and completion tokens/second when the runtime returns token usage;
- host CPU/RAM identity and optional runtime-process Working Set;
- before/after GPU snapshots, per-device VRAM/utilization, and nvidia-smi --query-compute-apps process memory when available;
- query SHA-256 values instead of raw query text.

## Interpretation and limits

- This is a sequential baseline with concurrency fixed at one. It does not measure scheduler queueing, multi-agent contention, or failover under load.
- GPU samples are taken around each request, so very short VRAM peaks can be missed.
- Device-wide VRAM is not attributable to CRAI alone. Per-process memory depends on NVIDIA driver support for the compute-app query.
- RuntimeBudget KV-cache and model-weight values remain estimates unless verified against the loaded model/runtime metadata.
- Run separate trials for each model/profile and keep the model, context size, generation parameters, query corpus, driver, and machine load fixed when comparing results.
- Do not compare a cold model load with a warmed run. Record startup/load time separately.
- This benchmark is not an acceptance pass for runtime optimization until representative concurrent, memory-pressure, failover, and soak workloads have also been measured.

## Suggested experiment sequence

1. Run once after a fresh runtime start and label it cold-start.
2. Run a warmed sequential baseline with at least 60 requests.
3. Repeat with the same model/context and compare p50/p95/p99, throughput, error rate, and GPU memory.
4. Use the existing backend/evaluation/stress-knowledge-query.ps1 for concurrent Knowledge API load. Do not interpret it as direct model-inference throughput.
5. Test failover and memory pressure separately, recording the active model ID and runtime transition events for every run.

## Live runtime metadata and VRAM telemetry

Run `scripts/Measure-CraiRuntimeTelemetry.ps1` alongside an active llama.cpp server. It samples `/props` and `nvidia-smi`, records observed context/model fields, and explicitly reports `NOT_EXPOSED_BY_RUNTIME_PROPS` when KV allocator fields are absent. Context length is never represented as KV memory usage. Example:

```powershell
.\\scripts\\Measure-CraiRuntimeTelemetry.ps1 -RuntimeBaseUrl 'http://127.0.0.1:8081' -DurationSeconds 300 -SampleIntervalSeconds 2 -ExpectedModelId $env:CRAI_TEXT_MODEL_ID -OutputPath '.\\artifacts\\runtime-telemetry.json'
```


## Failover request-continuity test

Run this while the primary and fallback runtimes are configured:

~~~powershell
.\\scripts\\Test-CraiRuntimeFailoverContinuity.ps1 -BackendBaseUrl 'http://127.0.0.1:1869' -QueriesFile '.\\scripts\\runtime-queries.sample.txt' -Concurrency 2 -DurationSeconds 300 -OutputPath '.\\artifacts\\runtime-failover-continuity.json'
~~~

The harness sends concurrent requests through Backend `/api/chat`, while
sampling `/api/runtime/status`. When prompted, manually stop/isolate the
primary llama.cpp process, wait for failover activation, then restore it.
The script does not stop processes. PASS requires both transitions and at
least 95% successful non-empty responses; inspect request errors and latency
before treating the runtime as operationally resilient.



## Per-process resource attribution

The Windows collector now emits a separate `process_attribution` object for each observed process in `ProcessNames`. Each entry is keyed by process name and PID and can contain:
- `cpu_percent`: sampled CPU time delta normalized against the machine's logical processor count;
- `memory_mb`: process Working Set at the second sample;
- `vram_mb`: NVIDIA compute-process memory when `nvidia-smi --query-compute-apps` exposes that PID.

The Backend persists this separately from `agent_attribution`. These are different dimensions: process attribution identifies OS processes, while Agent attribution must identify logical CRAI Agents. Do not infer per-Agent CPU/RAM/VRAM from process-level values when several Agents share the Backend process. Missing per-process VRAM remains null when the driver does not expose the process.

Collect a sample with:

~~~powershell
.\\scripts\\Collect-CRAIResourceTelemetry.ps1 -ProjectId '<project-id>' -Once
~~~

Before relying on telemetry changes, run the repository-wide PowerShell parser check in Windows PowerShell 5.1 or later:

~~~powershell
.\\scripts\\Test-CraiPowerShellSyntax.ps1
~~~

This parser check is separate from runtime acceptance. It does not prove that Windows performance counters, NVIDIA process accounting, or the Backend API are returning correct live values.


## Request-level Agent and admission telemetry

The Backend records request-level rows in `engineering_llm_request_metrics` for non-streaming completions and explicit SSE streams. A cancelled SSE stream persists elapsed request latency and TTFT when a first content delta was observed; inference latency, completion token count, and tokens/sec remain unknown for that partial row. For requests carrying a validated, live DAG dispatch lease, the row is attributed to the scheduler's persisted `agent_role`, task ID, and dispatch ID. The role is read from `agent_task_dispatches`, not trusted from a caller-supplied role field.

`queue_wait_ms` is measured on the `RuntimeLease` for that request, from admission enqueue until local/shared admission and the local request slot are acquired. It is not the model's inference duration. External runtime URLs that bypass RuntimeManager leave this field unknown.

The resource status response exposes the latest LLM request and up to 100 recent request records, including role and dispatch identity. This enables per-role inference and admission analysis. It does **not** imply per-Agent OS CPU/RAM/VRAM attribution: Agents may share the Backend process and overlap in time. Accurate per-Agent CPU/RAM accounting requires explicit execution spans plus scheduler-aware attribution; VRAM requires runtime-level model/context ownership or native allocator telemetry.

TTFT remains null for the non-streaming completion path. Explicit `stream: true` requests timestamp the first non-empty content delta. Do not substitute request latency or prompt prefill time for TTFT.


## Guarded runtime calibration comparison

After producing one warmed baseline and one report per candidate configuration with the same model, query corpus, request count, max token count, concurrency, and GPU identity, compare them without changing the active runtime:

~~~powershell
.\\scripts\\Compare-CraiRuntimeCalibration.ps1 -BaselineReport '.\\artifacts\\baseline.json' -CandidateReports @('.\\artifacts\\candidate-a.json','.\\artifacts\\candidate-b.json') -MaxVramMiB 11000 -OutputPath '.\\artifacts\\runtime-calibration.json'
~~~

The comparator rejects non-PASS candidates, model/workload/query-corpus/GPU mismatches, error-rate regressions, candidates exceeding the caller's observed VRAM budget, and P95 regressions beyond the explicitly supplied tolerance. It selects the highest-throughput eligible candidate only when it beats baseline throughput. The output is always `ANALYSIS_ONLY`; it never edits router profiles, restarts llama.cpp, or changes context/GPU layers/MoE cache.

This is the first calibration gate, not the final optimizer. The sequential benchmark cannot determine the best multi-Agent concurrency, and before/after VRAM snapshots are not a true transient peak. A future calibration runner must execute controlled candidate trials, capture full runtime configuration fingerprints, include concurrent soak results, and require explicit approval before applying a selected profile.
