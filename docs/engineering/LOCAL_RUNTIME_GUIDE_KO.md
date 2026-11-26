# CRAI 로컬 Runtime 운영 가이드

> 작성일: 2026-11-26  
> 대상: Windows 11 로컬 개발 PC  
> 저장소: `D:\\SaveProject\\AI\\CRAI`

이 문서는 CRAI의 General Runtime과 Asset/Vision Runtime을 로컬 PC에서 구성하고 검증하기 위한 운영 문서다. 저장소의 PowerShell 스크립트와 현재까지 전달된 실행 로그를 기준으로 작성했다. 실제 PC에서 아직 실행하지 않은 항목은 완료로 표시하지 않는다.

## 1. 목표 구성

| 역할 | 모델 | 용도 | Runtime 포트 |
|---|---|---|---|
| General Runtime | Qwen | 일반 대화, 코드 및 엔지니어링 작업 | `8081` |
| Asset/Vision Runtime | Gemma 3 4B IT Q4_K_M | Asset 작업 및 이미지 입력 기반 Vision QA | 모델 Router를 통한 `8081` |

두 모델은 별도 역할로 노출하지만, 현재 Router 스크립트 기본값은 `MaxLoadedModels=1`이다. 따라서 두 모델을 GPU VRAM에 동시에 상주시킨다는 뜻이 아니라, 요청 역할에 따라 모델을 전환해 사용하는 구성이다.

Embedding Runtime은 별도 프로세스이며 기존 구성의 포트는 `8082`다. 이번 문서의 General/Vision 모델 전환과 혼동하지 않는다.

## 2. 현재 확인된 Gemma 설치 및 단독 실행

2026-11-25 사용자 실행 로그에서 다음 항목이 확인됐다.

- `llama.cpp`: `0.9.0-dev`, build `12144`, commit `69ee2ecc0`
- `gemma-3-4b-it-Q4_K_M.gguf` 다운로드 완료
- `mmproj-model-f16.gguf` 다운로드 완료
- llama.cpp가 multimodal model 및 projector를 로드하고 `127.0.0.1:8083`에서 대기 상태로 진입

사용한 실행 명령:

```powershell
$env:HF_HOME = "C:\\RYOMA-AI\\Models\\HuggingFace"
New-Item -ItemType Directory -Force $env:HF_HOME | Out-Null

llama-server.exe --version

llama-server.exe `
    -hf ggml-org/gemma-3-4b-it-GGUF `
    --host 127.0.0.1 `
    --port 8083 `
    --ctx-size 8192 `
    --n-gpu-layers 99
```

**중요:** 이 실행은 Hugging Face 캐시를 이용한 Gemma 단독 기동 확인이다. CRAI Model Router에 등록되었거나 Backend가 Gemma를 호출한다는 증거는 아니다. 또한 시작 로그의 Vulkan 장치 및 CPU fallback 경고가 있었으므로 NVIDIA CUDA 가속이 정상 동작한다고 단정하지 않는다. 실제 가속 여부는 별도로 측정해야 한다.

## 3. 저장소에 포함된 관련 스크립트

### Gemma 파일 설치

파일: `scripts/Install-CraiGemma3Vision.ps1`

기본 저장 위치:

```text
C:\\RYOMA-AI\\Models\\Gemma3-4B-Q4_K_M
```

필수 파일:

- `gemma-3-4b-it-Q4_K_M.gguf`
- `mmproj-model-f16.gguf`

기본 동작은 Hugging Face CLI `hf download`를 호출해 두 파일을 지정 디렉터리에 다운로드하는 것이다. 이미 HF 캐시에 파일이 존재한다고 해서 이 스크립트의 대상 디렉터리에도 파일이 있다고 가정하면 안 된다. 재다운로드 전에 실제 파일 위치와 크기를 확인한다.

다른 모델 루트를 사용할 경우:

```powershell
$env:CRAI_MODELS_DIR = "D:\\RYOMA-AI\\Models"
.\\scripts\\Install-CraiGemma3Vision.ps1
```

위 명령은 예시다. 실제 대상 디렉터리에 파일이 이미 있는지 먼저 확인한다.

### Model Router 시작

파일: `scripts/Start-CraiModelRouter.ps1`

스크립트에서 확인한 기본값:

| 설정 | 기본값 |
|---|---|
| Host | `127.0.0.1` |
| Port | `8081` |
| Models Directory | `C:\\RYOMA-AI\\Models` 또는 `CRAI_MODELS_DIR` |
| Qwen 경로 | `C:\\RYOMA-AI\\Models\\Qwen3.6-35B-A3B\\Qwen3.6-35B-A3B-Q4_K_M-verified.gguf` |
| Gemma 경로 | `C:\\RYOMA-AI\\Models\\Gemma3-4B-Q4_K_M\\gemma-3-4b-it-Q4_K_M.gguf` |
| Qwen Context | `32768` |
| Gemma Context | `8192` |
| GPU Layers | `99` |
| 최대 로드 모델 수 | `1` |
| Startup Timeout | `90`초 |

**경로 주의:** 저장소 README에 기록된 Runtime Home은 `D:\\RYOMA-AI`지만 Router 스크립트의 기본 모델 경로는 `C:\\RYOMA-AI`다. 현재 PC의 실제 파일 위치가 D:라면 환경 변수 또는 파라미터로 경로를 명시해야 한다. 기본값이 현재 PC와 일치한다고 가정하지 않는다.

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
$env:CRAI_TEXT_MODEL_PATH = "D:\\RYOMA-AI\\Models\\Qwen3.6-35B-A3B\\Qwen3.6-35B-A3B-Q4_K_M-verified.gguf"
$env:CRAI_VISION_MODEL_PATH = "D:\\RYOMA-AI\\Models\\Gemma3-4B-Q4_K_M\\gemma-3-4b-it-Q4_K_M.gguf"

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
3. Qwen과 Gemma 모델이 각각 정확히 한 항목으로 식별되는지 확인
4. Vision 모델의 `architecture.input_modalities`에 `image`가 포함되는지 확인
5. 현재 Windows 사용자 환경 변수에 `CRAI_TEXT_MODEL_ID`, `CRAI_VISION_MODEL_ID`가 저장됐는지 확인
6. CRAI Backend를 재시작해 변경된 사용자 환경 변수를 반영

Router는 `--no-models-autoload`로 시작한다. 즉, 시작만으로 모델이 자동 로드되는 구성이 아니다. CRAI Backend가 요청에 맞는 모델을 명시적으로 로드하는 동작까지 확인해야 한다.

## 4. 상태 확인

```powershell
Invoke-RestMethod http://127.0.0.1:8081/health
Invoke-RestMethod http://127.0.0.1:8081/models | ConvertTo-Json -Depth 10

[Environment]::GetEnvironmentVariable("CRAI_TEXT_MODEL_ID", "User")
[Environment]::GetEnvironmentVariable("CRAI_VISION_MODEL_ID", "User")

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

## 5. 중지 및 안전 수칙

현재 저장소의 `scripts` 디렉터리에는 `Start-CraiModelRouter.ps1`는 있지만 이에 대응하는 `Stop-CraiModelRouter.ps1`는 확인되지 않았다. 따라서 이 문서에서는 자동 중지 명령을 제공하지 않는다.

- 포트 번호만 보고 프로세스를 강제 종료하지 않는다.
- Router가 기록한 PID 파일은 `%LOCALAPPDATA%\\CRAI\\runtime-router\\router.pid`다.
- PID 파일의 값이 현재 프로세스의 실행 파일 및 명령행과 일치하는지 확인한 뒤 종료 여부를 판단한다.
- 다른 프로세스가 해당 PID를 재사용했을 가능성도 고려한다.
- 기존 CRAI Runtime 또는 Backend가 사용 중인 포트를 임의로 중단하지 않는다.

Router 로그 및 설정 파일 위치:

```text
%LOCALAPPDATA%\\CRAI\\runtime-router\\router.stdout.log
%LOCALAPPDATA%\\CRAI\\runtime-router\\router.stderr.log
%LOCALAPPDATA%\\CRAI\\runtime-router\\models.ini
%LOCALAPPDATA%\\CRAI\\runtime-router\\router.pid
```

## 6. 아직 완료로 판단할 수 없는 검증

아래 항목은 실제 PC에서 결과를 수집하기 전까지 미완료다.

- [ ] 현재 Qwen GGUF의 실제 경로와 파일 크기 확인
- [ ] Gemma GGUF와 mmproj를 Router가 검색하는 모델 디렉터리에 배치
- [ ] Router 옵션 지원 여부 확인
- [ ] Router 시작 및 `/health`, `/models` 검증
- [ ] Qwen/Gemma 모델 ID와 Image modality 확인
- [ ] Backend 재시작 후 General 요청이 Qwen으로 전달되는지 확인
- [ ] Asset Vision 요청이 Gemma로 전달되는지 확인
- [ ] General → Asset → General 전환 시 이전 모델 unload 및 다음 모델 load 확인
- [ ] 실제 이미지 입력 요청 성공 확인
- [ ] `nvidia-smi`로 VRAM, GPU 사용률, 프로세스 및 CPU fallback 여부 측정
- [ ] Router 중지 및 재시작 절차 검증

## 7. 다음 작업 범위

이번 문서는 Runtime 운영 경로와 검증 절차를 기록한다. Knowledge Base 문서를 General/Qwen용과 Asset/Gemma용으로 분류하는 작업은 포함하지 않는다. Runtime 전환이 실제로 검증된 다음 별도 작업으로 진행한다.

---

문서 갱신 시 실제 실행 날짜, 사용한 명령, 로그 위치, 성공/실패 결과를 함께 기록한다. 로그나 측정값이 없는 항목은 완료로 표시하지 않는다.
