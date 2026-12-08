# Strata 기술 CRAI 적용성 및 통합 기록

## 목적

Strata의 Expert Cache, Expert Profile Learning, Pinned Host Memory, CPU Worker Pool, Async Expert Prefetch, Runtime Calibration 아이디어를 CRAI의 Windows-native llama.cpp 구조에 맞춰 평가한다. Strata의 C++ CUDA Expert 실행 경로를 CRAI Rust Backend에 그대로 복사하지 않는다.

## 현재 CRAI에서 이미 제공하는 대응 기능

| Strata 아이디어 | CRAI 대응 | 판단 |
|---|---|---|
| Adaptive Expert Cache | llama.cpp launcher의 `--cpu-moe`, `--moe-cache-mib`, `--moe-cache-cpu-share` capability detection 및 preset 설정 | llama.cpp 구현을 사용한다. Strata의 CUDA VMM Expert Cache 코드를 이식하지 않는다. |
| Runtime GPU Fit | `--fit`, `--fit-target` 지원 여부를 런타임 `--help`에서 확인하고 GPU placement preset 구성 | 기존 기능 유지 |
| File-backed / lazy loading | `--load-mode mmap`, 지원 시 `--lazy-mode auto` | RAM pressure와 startup 특성을 측정하면서 유지 |
| Adaptive admission | Resource Intelligence 진단과 RuntimeManager의 LLM admission cap | 이미 통합됨. 경고/위험 상태에서 새 요청만 제한하고 in-flight 요청은 종료하지 않는다. |
| CPU worker scheduling | Resource Intelligence의 DAG effective parallelism과 RuntimeManager admission | CRAI의 Tokio/DAG 경로에서 제어한다. Strata의 C++ CPU pool/Processor Group affinity를 무리하게 이식하지 않는다. |
| Runtime calibration | Windows sequential benchmark, concurrent soak, runtime telemetry, failover continuity scripts | 측정 도구는 존재한다. workload별 baseline과 비교가 필요하다. |

## 이번 변경

`Start-CraiModelRouter.ps1`가 생성하는 `router.json`에 다음을 기록한다.

- 실제 모델 ID, GGUF 전체 shard 크기
- preset SHA-256
- context size, GPU layer 요청값, Auto Fit 및 Fit Target
- CPU MoE 사용 여부, Expert cache 크기 및 CPU share
- MaxParallel / MaxLoadedModels
- mmap/lazy-loading 사용 여부
- llama.cpp `--help`에서 확인된 기능 capability
- Router health 준비 상태, model autoload 비활성화 및 모델 load 상태 구분, /models에서 확인한 image modality metadata

이 정보는 진단 및 benchmark 재현성을 위한 metadata다. 런타임 옵션이나 GPU/RAM 사용량을 자동 변경하지 않는다.

## 이식하지 않는 항목과 이유

### Strata Expert Cache / CUDA VMM

Strata의 Expert residency와 routing profile은 해당 엔진의 MoE Expert load/dispatch 경로와 결합되어 있다. CRAI는 llama.cpp HTTP runtime을 사용하므로 Backend에서 Expert residency를 직접 제어할 수 없다. llama.cpp가 제공하는 CPU MoE/cache 기능을 우선 사용하고, Strata 코드를 가져오려면 llama.cpp 내부 Expert execution 경로에 대한 별도 fork/integration이 필요하다.

### Pinned Host Memory

Pinned memory는 CUDA host registration과 실제 tensor transfer 경로에서 적용되어야 한다. Backend Rust process에서 임의로 model memory를 pin하는 것은 llama.cpp allocator의 소유권과 일치하지 않는다. llama.cpp가 지원하는 메모리 경로를 우선하고, 별도 native patch는 transfer profiling으로 병목이 입증된 경우에만 검토한다.

### Async Expert Prefetch

Prefetch는 다음 Expert 사용을 예측할 수 있는 dispatch/routing 지점이 있어야 한다. HTTP Backend 계층에는 해당 정보가 노출되지 않으므로 Backend에서 가짜 prefetch queue를 추가하지 않는다.

### CPU affinity / NUMA worker pool

Tokio async worker와 llama.cpp inference worker의 스레드 소유권은 다르다. Backend에서 전체 프로세스 affinity를 바꾸면 네트워크 및 async executor까지 함께 제한할 수 있다. CPU saturation 증거와 llama.cpp thread-level controls를 확인하기 전에는 affinity를 강제하지 않는다.

## 검증 기준

1. 동일 model/context/query corpus/driver 조건에서 sequential baseline을 수집한다.
2. Concurrency 1, 2, 4, 8로 soak를 반복해 throughput, p50/p95/p99, error rate, peak VRAM, process Working Set을 비교한다.
3. CPU MoE 및 Expert cache를 변경할 때는 매번 router preset hash와 runtime tuning metadata를 보존한다.
4. Resource Intelligence telemetry를 함께 수집하고 CPU, RAM, VRAM, queue wait, inference latency를 분리해 해석한다.
5. failover continuity와 memory-pressure acceptance를 별도로 통과해야 안정성 개선으로 판정한다.

성능 개선율은 같은 조건의 측정 결과가 확보되기 전까지 추정치로만 취급한다.


## Pinned native llama.cpp source baseline

CRAI now defines a reproducible source baseline in `third_party/llama.cpp.lock.json`:

- Upstream: `https://github.com/ggml-org/llama.cpp.git`
- Release tag: `b13046`
- Exact commit: `90cbf22e99562f00938dfbc679994686301a49ed`
- Build target: Windows x64, Visual Studio 2022, Release, CUDA enabled, llama-server enabled.

The selected release is an upstream pre-release, not a claim of stable-production support. The lock records the exact commit so subsequent upstream movement cannot silently change the source. `scripts/Initialize-CraiLlamaCpp.ps1` clones/fetches that exact commit, checks the repository origin and verifies the full SHA before optional CMake configuration/build. Source acquisition is the default; `-Build` explicitly opts into the CUDA build.

The source itself is intentionally not vendored into the CRAI repository. CRAI now maintains an ordered four-patch series under `third_party/patches/llama.cpp/` and the acquisition script applies it only after verifying the pinned upstream commit. The MoE telemetry snapshot is synchronized against concurrent inference updates. The current patches expose standard KV allocator/cell counters, aggregate MoE cache counters, and a `/props` snapshot. The server snapshot synchronizes pending backend work before reading live KV occupancy and may therefore wait for in-flight inference. `kv_used_bytes` is allocated K/V tensor storage; active cell occupancy is a separate counter. Run the acquisition script in the Windows development environment, inspect the applied diff, build `llama-server`, and cross-check the emitted counters against known allocations. The initial native patch does not infer KV bytes from context length or process VRAM.

## Native llama.cpp integration gate

The CRAI repository currently contains the launcher, HTTP Backend integration, and measurement scripts, but no vendored llama.cpp source tree. Therefore Expert Profile Learning, true Expert residency control, CUDA pinned staging, asynchronous Expert prefetch, and allocator-level KV accounting cannot be completed by adding Rust Backend code alone.

The native work is gated on introducing a reproducible llama.cpp source/build dependency (pinned upstream commit and build options) and keeping the Windows production runtime on that exact build. Do not patch an unspecified locally installed `llama-server.exe`.

### Required native instrumentation before optimization

1. Expose per-layer MoE routing observations with model/layer/expert identity, invocation count, and bounded sampling. Do not log prompt content.
2. Expose Expert residency state and cache hit/miss/eviction counters, with explicit device and host memory budgets.
3. Expose actual KV allocator capacity, occupied cells/blocks, and bytes by K/V cache type. Context token capacity is not allocator usage.
4. Expose transfer bytes, transfer duration, pinned/pageable path, prefetch hit/miss, and synchronization stalls.
5. Correlate all native counters with a stable runtime instance ID, model fingerprint, context configuration, and process ID.

### Native optimization sequence

- **Profile first:** instrument the existing llama.cpp CPU MoE and cache path. Establish whether Expert reload/transfer is a material bottleneck.
- **Expert Profile Learning:** persist bounded routing-frequency statistics keyed by model fingerprint and layer. Include decay/aging so stale workloads do not dominate.
- **Adaptive Expert Cache:** add a budgeted residency policy only after hit/miss and eviction counters exist. Use conservative admission, bounded residency, and a deterministic fallback to the upstream path.
- **Pinned Host Memory:** add only inside the native allocator/transfer owner. Require allocation failure fallback, registration lifetime tests, and no pinning of arbitrary Backend memory.
- **Async Prefetch:** start with one-layer lookahead and bounded in-flight transfers. Cancel stale prefetches and fall back to synchronous load when prediction misses.
- **CPU Worker Scheduling:** tune llama.cpp inference threads independently from Tokio and DAG workers. Windows Processor Group/NUMA behavior must be measured before affinity is enabled.

### Acceptance gates

- Upstream-compatible build and a documented patch set; no silent local binary replacement.
- CPU-only fallback and CUDA path tests.
- Cache hit/miss, eviction, prefetch accuracy, transfer latency, and KV allocator counters cross-checked against known allocations.
- OOM and allocation-failure fallback without process corruption.
- Same model fingerprint, context, prompt corpus, driver, and machine load for baseline/candidate comparisons.
- No default enablement until the candidate improves the target bottleneck without increasing error rate or violating the VRAM budget.

This work remains **not implemented** until the native source/build integration and these measurements exist. The current HTTP-level telemetry and calibration comparator are prerequisites, not substitutes.


## CRAI Native telemetry ingestion contract

The Backend now exposes a project-scoped native telemetry ingestion/history API and persists allocator/cache snapshots in the Agent SQLite database. The contract is designed for actual allocator and cache observations, not context-length estimates or process-wide VRAM guesses. See `backend/src/native_runtime_telemetry.rs`.

The native producer patch series is now authored against pinned llama.cpp `90cbf22e99562f00938dfbc679994686301a49ed`: it instruments standard KV allocator/cell state and aggregate MoE cache counters, then exposes a snapshot through llama-server `/props`. These patches are not yet applied to a Windows source checkout or compiled, and the `/props` payload is not yet collected and posted to CRAI. Specialized memory wrappers and per-layer MoE telemetry remain gaps. The Backend endpoint and unapplied patch files do not satisfy the native integration gate.
