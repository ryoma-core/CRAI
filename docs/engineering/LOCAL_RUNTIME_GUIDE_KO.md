# CRAI 로컬 Runtime 운영 가이드

> 작성일: 2026-11-26  
> 대상: Windows 11 로컬 개발 PC  
> 저장소: `D:\\SaveProject\\AI\\CRAI`

이 문서는 CRAI의 General Runtime과 Asset/Vision Runtime을 로컬 PC에서 구성하고 검증하기 위한 운영 문서다. 저장소의 PowerShell 스크립트와 현재까지 전달된 실행 로그를 기준으로 작성했다. 실제 PC에서 아직 실행하지 않은 항목은 완료로 표시하지 않는다.

## 1. 목표 구성

| 역할 | 모델 | 용도 | Runtime 포트 |
|---|---|---|---|
| General Profile | Qwen4-35B-A3B Q4_K_M | 대화, 코드, 추론 및 엔지니어링 작업 | 8081 |
| Asset Profile | General과 동일한 Qwen4 모델 | 이미지 이해, Blender Render 및 Asset Vision QA | 8081 |
| Embedding Runtime | Qwen3-Embedding-0.6B | Knowledge Retrieval 및 Vector Embedding | 8082 |

General과 Asset은 별도 모델이 아니다. 두 Profile은 동일한 Qwen4 모델 ID를 공유하며, Profile 전환은 요청 정책과 자원 분류를 바꾸지만 같은 모델을 unload/reload하지 않는다. Embedding Runtime은 독립 프로세스와 모델을 유지한다.

## 2. Unified Qwen4 Runtime

현재 Generation 모델의 기본 경로:

    D:\RYOMA-AI\Models\Qwen4-35B-A3B\Qwen4-35B-A3B-Q4_K_M-00001-of-00003.gguf

Qwen4 GGUF는 3개 shard 전체가 필요하다. Router는 shard 집합을 확인하고 전체 파일 크기를 계산한다. CRAI_TEXT_MODEL_PATH를 Generation 모델의 기준 경로로 사용한다. 별도 Vision 모델 경로, 모델 ID 또는 Vision 전용 가중치 설정은 사용하지 않는다.

### Model Router 시작

파일: `scripts/Start-CraiModelRouter.ps1`

스크립트에서 확인한 기본값:

| 설정 | 기본값 |
|---|---|
| Host | `127.0.0.1` |
| Port | `8081` |
| Models Directory | `D:\\RYOMA-AI\\Models` 또는 `CRAI_MODELS_DIR` |
| Qwen 경로 | `D:\\RYOMA-AI\\Models\\Qwen4-35B-A3B\\Qwen4-35B-A3B-Q4_K_M-00001-of-00003.gguf` |
| Qwen Context | `8192` |
| GPU Layers | `99` (AutoFit 미지원 빌드의 fallback) |
| AutoFit | `true` (지원 빌드에서 자동 GPU layer fitting) |
| Fit Target | `1024 MiB` |
| CPU MoE Offload | 기본 비활성화, `-EnableCpuMoe`로 Text 모델에 선택 적용 |
| MoE GPU Cache | `-MoeCacheMiB`로 명시, 기본 `0 MiB` |
| MoE Cache Miss CPU Share | `-MoeCacheCpuShare`로 설정, 기본 `0.0` |
| File-backed Model Loading | 지원 빌드에서 `load-mode = mmap` |
| Lazy Tensor Loading | 지원 빌드에서 `lazy-mode = auto` |

Text 모델이 실제 MoE 아키텍처이고 설치된 llama.cpp가 해당 옵션을 지원할 때만 다음처럼 명시적으로 활성화한다.

```powershell
.\scripts\Start-CraiModelRouter.ps1 -EnableCpuMoe -MoeCacheMiB 4096 -MoeCacheCpuShare 0.15
```

이 설정은 MoE expert weight를 CPU에 두고, 지정한 크기의 expert cache를 GPU에 유지한다. Cache miss 중 `MoeCacheCpuShare` 비율은 CPU에서 계산한다. Dense 모델에는 적용 효과가 없으며 기본값은 비활성화다. 실행 스크립트는 `llama-server --help`에서 필요한 옵션을 확인하고, 지원되지 않으면 시작 전에 오류를 반환한다. CPU expert weight는 Host RAM을 사용하며 처리량이 낮아질 수 있다.
| 최대 로드 모델 수 | `1` |
| Startup Timeout | `90`초 |

**경로 정책:** Qwen4 설치 스크립트는 `CRAI_MODELS_DIR`가 설정되어 있으면 해당 경로를 모델 루트로 사용하고, 미설정이면 `CRAI_HOME\Models`를 사용한다. Router도 같은 우선순위로 모델 루트를 결정한다. 두 스크립트가 동일한 `CRAI_MODELS_DIR` 값을 사용하도록 유지한다.

Router는 다음 llama.cpp 옵션이 `llama-server.exe --help`에 존재하는지 먼저 확인한다.

- `--models-dir`
- `--models-preset`
- `--models-max`
- `--no-models-autoload`

필요 옵션이 없으면 프로세스를 시작하지 않고 종료한다. 또한 지정 포트에 이미 Listener가 있으면 기존 프로세스를 종료하지 않고 시작을 거부한다.

### Router 실행 예시

아래 경로는 저장소 README의 D: Runtime Home을 사용하는 예시다. 실행 전 각 파일이 실제 존재하는지 확인한다.

```powershell
$env:CRAI_MODELS_DIR = "D:\\RYOMA-AI\\Models"
$env:CRAI_TEXT_MODEL_PATH = "D:\\RYOMA-AI\\Models\\Qwen4-35B-A3B\\Qwen4-35B-A3B-Q4_K_M-00001-of-00003.gguf"

.\\scripts\\Start-CraiModelRouter.ps1
```

llama-server 실행 파일이 PATH에 없다면 `-LlamaServerPath`에 실제 실행 파일 경로를 전달한다.

```powershell
.\\scripts\\Start-CraiModelRouter.ps1 `
    -LlamaServerPath "D:\\RYOMA-AI\\bin\\llama.cpp\\llama-server.exe"
```

Router 시작에 성공하면 다음 작업을 수행한다.

1. `http://127.0.0.1:8081/health` 응답 확인
2. `http://127.0.0.1:8081/models`에서 모델 ID 확인
3. Text 모델이 정확히 한 항목으로 식별되는지 확인
4. GET /models가 `architecture.input_modalities`를 제공하면 `image` 포함 여부를 확인한다. 메타데이터가 없으면 실제 이미지 추론 테스트로 검증한다.
5. `CRAI_TEXT_MODEL_ID`가 Qwen4의 실제 Router model ID인지 확인
6. 관리자 PowerShell에서 scripts\Set-CraiRuntimeModel.ps1을 실행해 NSSM Backend 서비스 환경에 모델 ID와 가중치 예산을 반영
7. scripts\Set-CraiRuntimeEndpoint.ps1 -RuntimeUrl "http://127.0.0.1:8081"로 Backend 서비스의 Router 주소를 설정
8. CRAI Backend를 재시작해 서비스 환경 변수를 반영

**기존 Windows Runtime 서비스 주의:** 현재 저장소 밖의 기존 CRAI Launcher가 CRAI-Runtime 서비스를 직접 `llama-server.exe --model ...` 방식으로 시작한다면, 해당 프로세스는 CRAI RuntimeManager가 요구하는 Router 관리 API(`/models`, `/models/load`, `/models/unload`)를 제공하지 않는다. Router를 수동으로 시작하기 전에 기존 CRAI-Runtime 서비스를 중지하고 8081 포트가 비어 있는지 확인한다. Router가 실행 중일 때 기존 Launcher의 `crai start runtime` 또는 `crai start all`을 실행하지 않는다. 저장소의 Router 스크립트와 외부 Launcher의 서비스 수명주기 통합은 별도 마이그레이션 작업이다.

```powershell
Get-Service CRAI-Runtime
Get-NetTCPConnection -LocalPort 8081 -State Listen -ErrorAction SilentlyContinue

# 기존 direct llama-server 서비스가 실행 중이고 작업 중단이 허용될 때만:
Stop-Service -Name CRAI-Runtime
```

Router는 `--no-models-autoload`로 시작한다. 즉, 시작만으로 모델이 자동 로드되는 구성이 아니다. CRAI Backend가 요청에 맞는 모델을 명시적으로 로드하는 동작까지 확인해야 한다.

## 5. 상태 확인

```powershell
Invoke-RestMethod http://127.0.0.1:8081/health
Invoke-RestMethod http://127.0.0.1:8081/models | ConvertTo-Json -Depth 10

[Environment]::GetEnvironmentVariable("CRAI_TEXT_MODEL_ID", "User")
(Get-ItemProperty "HKLM:\SYSTEM\CurrentControlSet\Services\CRAI-Backend\Parameters" -Name AppEnvironmentExtra).AppEnvironmentExtra

Get-NetTCPConnection -LocalPort 8081 -State Listen |
    Select-Object LocalAddress, LocalPort, OwningProcess
```

Listener PID 확인 후 프로세스 정보를 조회한다.

```powershell
$listener = Get-NetTCPConnection -LocalPort 8081 -State Listen
$listener | ForEach-Object {
    Get-CimInstance Win32_Process -Filter "ProcessId = $($_.OwningProcess)" |
        Select-Object ProcessId, Name, ExecutablePath, CommandLine
}
```

## 5-1. 계층형 메모리 배치 계획 확인

Model Router 시작 스크립트는 선택된 GGUF 파일 크기를 계산해 다음 사용자 환경 변수를 기록한다.

- `CRAI_TEXT_MODEL_WEIGHTS_MIB`: Text GGUF 전체 크기. 표준 `-00001-of-NNNNN.gguf` 분할 파일이면 모든 shard 크기를 합산한다.

Backend를 재시작한 뒤 Runtime 상태에서 계층형 배치 계획을 확인한다.

```powershell
$runtime = Invoke-RestMethod http://127.0.0.1:8080/api/runtime/profile
$runtime.tiered_memory_plan | ConvertTo-Json -Depth 5

$status = Invoke-RestMethod http://127.0.0.1:8080/api/runtime/status
$status.model_memory | ConvertTo-Json -Depth 8
```

`model_memory`는 llama.cpp `GET /models`가 `memory` 필드를 제공하는 빌드에서만 실제 모델 메모리 정보를 표시한다. 구버전에서 필드가 없으면 `not_reported`로 반환하며 사용량을 추정해 실제 측정값처럼 표시하지 않는다.

계획은 현재 관측 가능한 용량을 기준으로 다음 순서로 모델 가중치의 배치를 추정한다. Live free VRAM에는 현재 프로세스의 할당도 반영되며, 현재 모델을 unload했을 때 회수될 VRAM은 추정하지 않는다. 따라서 현재 모델이 로드된 상태에서는 보수적으로 계산될 수 있다.

1. GPU VRAM: 실시간 free VRAM에서 reserve, KV cache, compute buffer를 제외
2. System RAM: Windows `GlobalMemoryStatusEx` 또는 Linux `/proc/meminfo`의 사용 가능 메모리에서 reserve 제외
3. NVMe-backed tier: `CRAI_NVME_CACHE_BUDGET_MIB`로 명시한 용량

주요 설정:

- `CRAI_VRAM_RESERVE_MIB` 기본 1024 MiB
- `CRAI_COMPUTE_BUFFER_MIB` 기본 512 MiB
- `CRAI_SYSTEM_RAM_RESERVE_MIB` 기본 4096 MiB
- KV Cache 계산에는 `CRAI_KV_CONTEXT_TOKENS`, `CRAI_KV_LAYERS`, `CRAI_KV_HEADS`, `CRAI_KV_HEAD_DIM`이 필요하다.
- `CRAI_NVME_CACHE_BUDGET_MIB` 기본 0 MiB

**중요:** `tiered_memory_plan`은 설정된 용량에 따른 배치 추정치다. 실제 CUDA allocation, llama.cpp layer offload, page pinning, prefetch 또는 NVMe cache를 수행하지 않는다. `unknown`은 필요한 입력이 없다는 뜻이며, `insufficient_capacity`는 현재 설정된 계층 용량으로 모델 가중치를 수용하지 못한다는 뜻이다. 실제 모델 로드 성공 여부와 VRAM/Host RAM 사용량은 별도로 측정한다.

## Runtime request admission

Router와 Backend의 동시 요청 수를 동일하게 맞춘다. `Start-CraiModelRouter.ps1 -MaxParallel 1`이 기본값이며, 이 값은 llama.cpp의 `parallel` preset/CLI 옵션과 Backend의 `CRAI_RUNTIME_MAX_IN_FLIGHT`에 함께 적용된다. Backend는 최대 16개까지 설정을 허용하지만 실제 Router parallel 값과 일치시켜야 한다. `CRAI_RUNTIME_QUEUE_TIMEOUT_SECS`는 Backend가 슬롯을 기다리는 최대 시간이며 기본 180초, 허용 범위 1~600초다. 대기열이 가득 차면 Backend는 무한정 요청을 쌓지 않고 admission timeout을 반환한다. Runtime status의 `request_admission`에서 최대 슬롯, 가용 슬롯, 대기 timeout을 확인할 수 있다. 동일한 llama.cpp 런타임을 여러 Backend 프로세스가 공유하면 RuntimeManager는 Agent SQLite DB의 만료형 admission lease로 전체 슬롯을 조정한다. 기본 클러스터 키는 정규화된 primary runtime URL이며, 서로 다른 URL 별칭이나 동일한 failover cluster를 공유하는 Backend는 모든 프로세스에 동일한 `CRAI_RUNTIME_ADMISSION_KEY`를 설정해야 한다. Backend 프로세스 간 `CRAI_RUNTIME_MAX_IN_FLIGHT` 값이 다르면 활성 lease가 있는 동안 새 프로세스는 설정 불일치로 fail-closed 된다. 설정을 변경하려면 모든 Backend를 중지한 뒤 다시 시작한다.

## 6. 중지 및 안전 수칙

Router 중지는 저장소의 전용 스크립트로 수행한다.

```powershell
.\scripts\Stop-CraiModelRouter.ps1
```

기본 포트가 아닌 포트로 시작했다면 동일한 포트를 전달한다.

```powershell
.\scripts\Stop-CraiModelRouter.ps1 -Port 8081
```

중지 스크립트는 PID 파일만 믿고 프로세스를 종료하지 않는다. Router가 시작 시 기록한 `router.json`의 PID, 실행 파일 경로, 시작 시각, 포트, `models.ini` 경로를 현재 프로세스의 CIM 정보와 대조한다. 하나라도 일치하지 않으면 프로세스를 건드리지 않고 중단한다. 이전 버전에서 생성한 메타데이터 없는 PID 파일은 기본적으로 종료하지 않으며, 기존 Router임을 확인한 뒤에만 `-AllowLegacyPid`를 명시해 실행할 수 있다. 이 호환 경로도 실행 파일명, `models.ini` 명령행 인수, 포트 Listener 소유 PID를 모두 확인한다.

- 포트 점유 프로세스를 임의로 종료하지 않는다.
- PID 재사용 또는 다른 llama-server 인스턴스일 가능성이 있으면 중지하지 않는다.
- 스크립트의 확인 프롬프트에서 승인한 경우에만 종료한다.
- 로그, 모델 파일, 모델 Router 설정은 중지 과정에서 삭제하지 않는다.
- Router 종료는 Backend 및 Embedding Runtime 종료를 의미하지 않는다.

Router 로그 및 설정 파일 위치:

```text
%LOCALAPPDATA%\CRAI\runtime-router\router.stdout.log
%LOCALAPPDATA%\CRAI\runtime-router\router.stderr.log
%LOCALAPPDATA%\CRAI\runtime-router\models.ini
%LOCALAPPDATA%\CRAI\runtime-router\router.pid
%LOCALAPPDATA%\CRAI\runtime-router\router.json
```

## 7. 아직 완료로 판단할 수 없는 검증

아래 항목은 실제 PC에서 결과를 수집하기 전까지 미완료다.

- [ ] 현재 Qwen GGUF의 실제 경로와 파일 크기 확인
- [ ] Router 옵션 지원 여부 확인
- [ ] Router 시작 및 `/health`, `/models` 검증
- [ ] General/Asset 모델 ID가 동일하고 Qwen4의 Image modality가 확인되는지 검증
- [ ] Backend 재시작 후 General 요청이 Qwen으로 전달되는지 확인
- [ ] Asset Vision 요청이 동일한 Qwen4 모델로 전달되는지 실제 이미지로 확인
- [ ] General → Asset → General 전환 시 이전 모델 unload 및 다음 모델 load 확인
- [ ] 실제 이미지 입력 요청 성공 확인
- [ ] `nvidia-smi`로 VRAM, GPU 사용률, 프로세스 및 CPU fallback 여부 측정
- [ ] Router 중지 및 재시작 절차 검증

## 8. 다음 작업 범위

이번 문서는 Runtime 운영 경로와 검증 절차를 기록한다. Knowledge Base는 모델별로 분리하지 않는다. Generation 모델과 Embedding 모델의 역할은 Runtime 구성으로 관리하며 Knowledge Source/Scope는 별도 기준을 따른다.

---

문서 갱신 시 실제 실행 날짜, 사용한 명령, 로그 위치, 성공/실패 결과를 함께 기록한다. 로그나 측정값이 없는 항목은 완료로 표시하지 않는다.
