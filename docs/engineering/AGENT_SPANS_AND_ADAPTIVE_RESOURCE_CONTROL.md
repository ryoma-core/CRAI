# Agent Execution Attribution, Streaming TTFT, and Adaptive Resource Control

## Current implementation boundary

The Backend validates Task Dispatch identity before an Agent chat request and persists request-level LLM metrics with agent_role, task_id, dispatch_id, and admission queue wait. OS telemetry is collected at process granularity. These are related records, but they are not yet a complete Agent execution-span system.

A shared Backend or llama-server process may serve multiple overlapping Agents. Process CPU, Working Set, and process VRAM must therefore remain process-scoped unless the runtime supplies a trustworthy per-request/per-sequence attribution signal. Never divide shared process counters evenly among active Agents and label the result as measured usage.

## 1. Execution span contract

The next Backend implementation should persist one span per dispatch execution attempt, with these required identities:

- span_id: unique immutable execution span identifier.
- project_id, task_id, dispatch_id, agent_run_id, agent_role.
- lease_owner, lease_epoch, and attempt: copied from the verified dispatch lease.
- backend_instance_id, runtime_instance_id, runtime_model_id, runtime_process_id.
- started_at_unix_ms, ended_at_unix_ms, status, and failure_stage.

A span is opened only after the dispatch lease has been verified. Finalization must use the same dispatch ID, lease owner, and lease epoch so an expired worker cannot close a successor's span. Retries create new spans; they do not overwrite prior attempts.

Resource observations attach to a span only when the collector can establish an unambiguous owner. Otherwise record scope as process, runtime, or host, and keep agent_span_id null. Concurrent overlapping spans are an explicit ambiguity, not a reason to fabricate attribution.

## 2. Streaming LLM TTFT contract

ttft_ms means elapsed time from the Backend beginning the upstream streaming request to receiving the first non-empty choices[].delta.content payload. It is not total request latency, prompt prefill duration, or the first SSE comment/heartbeat.

The initial validation harness is scripts/Measure-CraiSseTtft.ps1. It talks directly to an OpenAI-compatible /v1/chat/completions endpoint with stream=true and records client-observed first-content-delta latency. This validates the upstream runtime's SSE behavior; it does not claim that the CRAI Backend route has been converted to streaming.

Backend integration requirements:

1. Preserve the existing non-streaming route and response contract.
2. Add an explicit streaming route or opt-in request mode.
3. Use a bounded SSE parser that handles chunk boundaries, CRLF, comments, [DONE], malformed frames, cancellation, and upstream errors.
4. Capture TTFT at the first non-empty content delta; do not wait for the complete body.
5. Persist the metric exactly once when the stream completes or fails, including partial-stream status.
6. Keep ttft_ms null when no content delta was observed.

## 3. Adaptive Resource Controller policy matrix

The controller must use fresh, validated telemetry and apply independent limits by workload class. Missing metrics never mean zero pressure.

| Pressure signal | DAG dispatch | LLM admission | Knowledge indexing | Asset jobs |
|---|---|---|---|---|
| CPU saturation | Reduce new dispatch slots | Reduce in-flight admission | Pause CPU-heavy extraction/chunking | Reduce Blender/geometry workers |
| Host RAM pressure | Reduce dispatch slots | Prefer lower concurrency; do not kill active requests | Pause memory-heavy batches | Reduce worker count and batch size |
| VRAM pressure | Avoid dispatching GPU-heavy Agent work | Serialize generation/admission when critical | Continue only CPU-safe stages | Defer GPU-backed asset stages |
| GPU compute saturation | Reduce GPU-bound tasks | Bound concurrent generation | Keep CPU-only indexing eligible | Reduce GPU-backed jobs |
| Disk contention | Reduce I/O-heavy DAG work | Avoid unnecessary model reloads | Reduce read/write batch concurrency | Defer large asset imports/exports |

Safety invariants:

- Admission control affects new work; it does not terminate in-flight requests.
- Every resource class has a configured minimum and maximum concurrency.
- Pressure escalation is immediate; recovery requires fresh samples below lower release thresholds for a sustained interval.
- Stale telemetry returns to conservative configured caps, never an assumed healthy maximum.
- Resource policy decisions include the signal, sample age, old/new capacity, and reason.
- Indexing and Asset workers must expose explicit pause/resume or concurrency controls before the controller may claim to control them.

## 4. Native llama.cpp integration gate

The repository currently uses an external llama.cpp-compatible HTTP runtime and does not contain a pinned llama.cpp source tree. Native KV allocator and Expert execution instrumentation cannot be implemented honestly against an unspecified external binary.

Before native changes:

1. Pin an upstream llama.cpp commit and record Windows build options/toolchain.
2. Build a reproducible local runtime artifact and record its SHA-256.
3. Add a versioned CRAI runtime adapter for KV cache capacity/occupancy and K/V cache types.
4. Add MoE expert routing/residency/cache hit/miss/eviction counters only where the pinned source exposes the real execution path.
5. Add transfer bytes/duration, pinned/pageable memory path, prefetch hit/miss, and synchronization stall metrics.
6. Keep unavailable counters null and expose source/version metadata with every sample.

No synthetic KV usage may be inferred from context length, token count, or process VRAM.

## Acceptance gates

- Span lifecycle tests cover success, error, cancellation, retry, expired lease, and stale lease-epoch finalization.
- Concurrent Agent tests prove process counters are not misattributed to individual spans.
- SSE tests cover split frames, empty deltas, comments, malformed frames, [DONE], early close, and cancellation.
- Controller tests cover each resource dimension independently, simultaneous pressure, stale telemetry, hysteresis, and recovery.
- Native runtime tests use the pinned binary and compare allocator counters against controlled allocations.
