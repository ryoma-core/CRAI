# Agent Execution Attribution, Streaming TTFT, and Adaptive Resource Control

## Current implementation boundary

The Backend now persists two lease-fenced span kinds:

- `agent_llm_invocation`: the dispatch-bound upstream LLM request, including streaming lifetime.
- `agent_orchestration`: the Agent Run's action/review/tool orchestration after its initial model response.

Both carry project, task, dispatch, Agent Run, role, lease owner, and lease epoch. Span creation and finalization are conditional on the live dispatch row still matching the same owner and epoch. Terminal dispatch states are accepted for finalization only when the same fencing identity remains. Retries create new spans; they do not overwrite prior attempts. A dropped orchestration future attempts to mark its span interrupted; a dropped SSE client attempts to mark its LLM span cancelled.

OS CPU, Working Set, and process VRAM remain process-scoped. The system does not divide shared process counters among overlapping Agents. Exact per-Agent CPU/RAM/VRAM attribution still requires isolated processes or trustworthy runtime-level request/sequence attribution.

## 1. Execution span contract and current API

The Resource Status response includes the latest 100 spans with span kind, task/dispatch/run identity, lease epoch, timestamps, duration, status, and failure stage. The backing table is `agent_execution_spans`.

A span is created only after a matching Dispatch lease has been checked. Both INSERT and terminal UPDATE verify the live dispatch row, lease owner, epoch, expiry, and eligible state. A stale worker cannot close a successor's span.

Resource observations are not automatically attached to a span merely because timestamps overlap. Process-level observations remain process-scoped until an unambiguous process/runtime identity is available.

## 2. Streaming LLM TTFT

`ttft_ms` is measured from the Backend starting the upstream request until it receives the first non-empty `choices[0].delta.content` SSE payload. It excludes comments, keepalives, empty deltas, reasoning-only deltas, and `[DONE]`.

The existing `/api/chat` endpoint now supports explicit `stream: true`. Callers that omit the field retain the non-streaming JSON contract. The Backend streams upstream bytes to the caller and persists request latency plus TTFT when the stream completes or fails. The Runtime admission lease remains held for the stream lifetime. Client cancellation attempts to close the associated span.

Current limitations:

- Streaming mode returns the upstream SSE stream directly. It does not append the non-streaming post-response CRAI enrichment, citation validation, or answer-gate metadata.
- Streaming metrics currently leave inference latency, completion token count, and tokens/sec unknown. They are not inferred from total latency.
- A client disconnect closes the span through a cancellation guard and persists a partial LLM metrics row containing elapsed request time plus TTFT when a first content delta was observed. Inference latency, completion token count, and tokens/sec remain unknown for an interrupted stream.
- The PowerShell probe `scripts/Measure-CraiSseTtft.ps1` remains useful for measuring the upstream llama.cpp endpoint independently.

SSE parser behavior is bounded and handles split lines/chunks, CRLF, comments, malformed/non-JSON frames, and a maximum partial-line buffer. TTFT is recorded only for the first non-empty text content delta.

## 3. Adaptive Resource Controller

The controller now gates new work across all four requested workload classes:

| Workload | Current control | Recovery behavior |
|---|---|---|
| DAG dispatch | Existing telemetry-aware `effective_parallelism` reduces new dispatch capacity | Fresh telemetry returns capacity toward policy limits |
| LLM | RuntimeManager pressure state reduces new request admission | TTL and existing hysteresis permit de-escalation; active requests are not killed |
| Knowledge indexing | Critical CPU/RAM pressure requests a pause at the next durable stage boundary | After recovery, the job remains paused and requires explicit resume |
| Asset jobs | Backend defers new Asset Job leases during warning/critical CPU, RAM, VRAM, or GPU-compute pressure and grants one fresh global Asset execution slot | New leases resume on a later poll after pressure clears and the active slot is released |

Knowledge indexing pause thresholds are deliberately conservative: critical diagnosis plus CPU at least 98%, host memory at least 95%, or free RAM below 512 MiB. The pause reason is persisted as `resource_pressure`; operator pause reasons are kept separate. Resume is intentionally not automatic, preventing a background restart without an operator's awareness.

Asset admission returns `job: null`, `deferred: true`, and a 15-second retry hint during warning/critical CPU, RAM, VRAM, or GPU-compute pressure. The Backend also grants at most one fresh running Asset Job globally across paired workers. The existing Agent heartbeat refreshes the running job timestamp; a crashed worker stops occupying the slot after the existing 30-minute stale-lease window. The gate never terminates an already-running Blender job.

Safety invariants:

- Admission control affects new work; it does not terminate in-flight requests.
- Missing or stale telemetry is not interpreted as zero pressure.
- Recovery is explicit for paused Knowledge Sync jobs.
- Resource decisions do not claim per-Agent process attribution.

## 4. Native llama.cpp integration gate

The source baseline is now pinned in `third_party/llama.cpp.lock.json` to upstream release tag `b13046`, exact commit `90cbf22e99562f00938dfbc679994686301a49ed`. `scripts/Initialize-CraiLlamaCpp.ps1` verifies the exact source commit before optional Windows x64 CUDA configuration/build.

The source is not yet vendored into CRAI and no native instrumentation patch has been applied. The pinned source inspection confirms useful internal instrumentation points:

- `src/llama-kv-cache.h/.cpp`: KV cache size, K/V types, per-stream cell structures, and `cells.get_used()` / `get_size()`.
- `src/llama-context.cpp`: context memory breakdown and the owned memory/MoE cache objects.
- `tools/server/server-context.cpp`: server `/props` route and live context access.
- `include/llama.h`: public context and model APIs, which do not expose all allocator internals.

The first native patch should expose allocator capacity bytes and occupied KV cells separately, with K/V cache types and per-backend buffer breakdown. The next patch should add bounded MoE expert routing/residency/cache counters and transfer/prefetch instrumentation. Do not infer occupied KV from context length, token count, or process VRAM.

Build target is Windows x64, Visual Studio 2022, Release, CUDA enabled, with `llama-server` enabled. The selected upstream tag is a pre-release; this is a pinned engineering baseline, not a stable-support claim.



## Verification status and remaining acceptance gates

Tests added to the repository but not executed in this session:

- Span fencing test covers stale epoch, reclaimed owner, and completion after the dispatch enters a terminal state.
- SSE parser tests cover split frames, empty deltas, comments, reasoning-only deltas, and first non-empty content.
- Asset admission tests cover critical versus non-critical resource diagnosis.
- Knowledge Sync test covers persisted resource-pause reason and explicit resume state.

Still required before production acceptance:

- Run `cargo fmt --all -- --check`, targeted Rust tests, and `cargo check --locked` locally.
- Exercise the opt-in SSE path against the pinned llama-server and verify real TTFT persistence, upstream error handling, and client-disconnect behavior.
- Add Agent Run retry/expiry/recovery tests and concurrent multi-Agent tests proving process counters remain unattributed when ownership is ambiguous.
- Add controller tests for combined pressure, stale telemetry, de-escalation, and recovery across all workload classes.
- Acquire/build the pinned llama.cpp source on Windows, then implement and test actual KV allocator and MoE instrumentation patches.
