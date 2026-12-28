# CRAI Runtime Root-Cause Diagnostics

This runbook is read-only. It does not restart services, change environment variables,
modify model files, or write to either CRAI SQLite database.

## Collect a runtime snapshot

Run from the repository root in an elevated PowerShell session when service metadata
requires administrator access:

```powershell
.\scripts\Inspect-CraiRuntimeEnvironment.ps1
```

The report is written to the current user's temporary directory. It contains:

- CRAI Windows service state, account, executable path, and service-specific Environment values.
- Running `llama-server.exe` and `crai-backend.exe` process command lines, process IDs, and memory.
- HTTP health and model-list probes for ports 8081 through 8084.
- Elasticsearch root and cluster-health probes.
- NVIDIA GPU memory, utilization, temperature, power, and compute-process snapshots.
- Selected non-secret process environment variables.

Command-line values matching common API-key, password, token, and secret patterns are redacted.
Review the report before sharing it. Process environment blocks are not exposed by
`Win32_Process`; the effective Backend configuration is confirmed by its startup log.

## Backend startup configuration

After rebuilding and restarting Backend, inspect these startup lines:

- `CRAI Elasticsearch Workspace configuration`: `enabled` and `required` show whether
  the Backend process received `CRAI_ELASTICSEARCH_URL` and whether startup is fail-closed.
- `CRAI Runtime configuration`: shows whether a dedicated `CRAI_REASONING_RUNTIME_URL`
  was received.
- `CRAI Retrieval configuration`: shows the effective Hybrid Retrieval and ANN flags.

The endpoint value itself is intentionally not logged, to avoid leaking URL credentials
or query parameters.

## Runtime separation policy

- Primary generation uses `CRAI_RUNTIME_URL` (default `http://127.0.0.1:8081`).
- Auxiliary Intent Analysis and Evidence Selection must use a different runtime origin.
  A different model name on the same llama-server origin is not independent capacity.
- Reviewer independence requires a different runtime origin, a different selected model,
  verified model identity, and distinct deployment-owned SHA-256 model fingerprints.
- Runtime origins are compared by scheme, host, and effective port. URL path aliases and
  loopback aliases (`localhost`, `127.0.0.1`, and `::1`) do not establish independence.

## Retrieval channel persistence

The RetrievalRun writer already persists `channel_hits` and `fallback_reasons` from
RetrievalRun metadata into `retrieval_channel_hits` and `retrieval_fallbacks`.
A zero channel-hit row count therefore does not by itself prove a SQLite writer defect.
Use the updated `Inspect-CraiSqliteHistory.ps1` report to inspect each run's
`channel_hit_count`, channel names, and fallback reasons. If channel hits remain zero,
check the Backend startup `hybrid_enabled` flag and the per-run fallback reasons before
changing persistence code.

## Verification boundary

This work adds diagnostics and fail-closed runtime identity checks. It does not claim
that GPU offload, model throughput, service environment propagation, or Elasticsearch
availability has been measured successfully until a fresh report and Backend startup log
are collected on the target Windows machine.


## Follow-up implementation (2026-12-29)

The runtime and SQLite reports identified a separate configuration defect in Chat Retrieval:

- Backend startup diagnostics read `CRAI_HYBRID_RETRIEVAL_ENABLED`, while the Chat request path read `CRAI_CHAT_HYBRID_RETRIEVAL_ENABLED`.
- The request path treated an unset flag as disabled, so the existing Navigation fallback was used even though the deployment diagnostics did not reveal the effective Chat flag.
- Both paths now use one resolver. The Chat-specific variable takes precedence, the legacy variable remains supported, and the default is enabled. ANN remains independently opt-in because it requires a compatible validated artifact.
- Korean query translation no longer leases the Primary Runtime. It runs only against an explicitly configured reasoning endpoint with a distinct canonical origin, and a process-local semaphore bounds concurrent translation. Without that endpoint the optional translation fallback is skipped and the original retrieval results are preserved.
- The runtime diagnostic script now reports both Chat/legacy retrieval flags and probes optional `CRAI-Reviewer` / `CRAI-Tester` Windows services.

The following items remain deployment/runtime verification tasks, not source-code fixes:

1. Reviewer and Tester require separate running Runtime endpoints and model files with distinct model IDs and SHA-256 fingerprints. The current workstation report showed ports 8083/8084 unavailable and no specialist URLs/models configured.
2. Qwen4-35B-A3B is larger than the installed GPU VRAM. Keep the current CPU-MoE/offload policy until controlled benchmarks and llama.cpp startup telemetry justify a change; blindly removing CPU-MoE can make the model fail to load.
3. Verify the Windows Backend startup log after rebuilding/restarting. It should report Hybrid Retrieval enabled and Elasticsearch Workspace enabled. Then inspect a new Retrieval Run for BM25 channel metrics and fallback reasons.
4. No CI, local compilation, or runtime test is implied by these source changes. Run the Windows build/test sequence on the target workstation.
