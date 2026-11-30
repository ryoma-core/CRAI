# CRAI

CRAI는 로컬 우선(local-first) 개인 엔지니어링 어시스턴트입니다. 이 저장소에는 Rust Backend, React/Vite Frontend, Windows Asset Agent가 포함되어 있습니다. 로컬 모델 Runtime과 통합 PowerShell Launcher는 `CRAI_HOME` 아래에 별도로 설치됩니다.

이 README는 현재까지 확인된 Windows 개발 워크스테이션 환경과 현재 체크아웃을 빌드, 테스트, 실행하는 데 사용하는 명령어를 기록합니다. **검증되지 않음(not verified)** 으로 표시된 값은 추측하지 말고 대상 컴퓨터에서 직접 확인해야 합니다.

## Windows 개발 워크스테이션

| 항목 | 현재 로컬 환경 |
|---|---|
| OS | Windows 11 |
| Repository 체크아웃 경로 | `D:\SaveProject\AI\CRAI` |
| CRAI Runtime/Data 경로 | `D:\RYOMA-AI` (`CRAI_HOME`) |
| Shell | Windows PowerShell 5.1 |
| Rust Toolchain | stable; `rustc 1.88.0`, `cargo 1.88.0` (마지막 기록 기준) |
| Node.js | `v26.13.0` (마지막 기록 기준) |
| npm | `11.20.0` (마지막 기록 기준) |
| Blender | `5.0.1`, 경로: `C:\Program Files\Blender Foundation\Blender 5.0\blender.exe` |
| llama.cpp | `0.9.0-dev`, build `12144` (마지막 기록 기준) |
| CPU | AMD Ryzen 9 7950X3D |
| Memory | 64 GB (32 GB × 2; EXPO 활성화 여부는 미검증) |
| GPU | NVIDIA GeForce RTX 4070 SUPER, VRAM 12 GB |

위 Tool 버전은 워크스테이션에서 관찰한 값이며, Repository가 강제하는 버전 고정값은 아닙니다. 빌드 차이를 진단하기 전에 설치된 버전을 확인하세요.

```powershell
$PSVersionTable.PSVersion
rustc --version
cargo --version
node --version
npm --version
& "$env:ProgramFiles\Blender Foundation\Blender 5.0\blender.exe" --version
& "$env:CRAI_HOME\bin\llama.cpp\llama-server.exe" --version
```

## CI 정책

일반적인 `master` Push와 Merge Request는 GitLab CI Pipeline을 생성해야 합니다. 일반 개발 Push에는 `[skip ci]`를 사용하지 마세요. 검증 실패의 근본 원인을 수정하고 Pipeline 결과를 기다리세요. Push로 Pipeline이 생성되었다는 사실만으로 성공이 입증되는 것은 아닙니다. 모든 Job이 성공적으로 완료되어야 합니다.

## 로컬 Runtime 구성

현재까지 확인된 로컬 경로입니다.

- Repository: `D:\SaveProject\AI\CRAI`
- Runtime Home: `D:\RYOMA-AI`
- llama.cpp 실행 파일: `D:\RYOMA-AI\bin\llama.cpp`
- Model: `%CRAI_HOME%\Models\Qwen3.6-35B-A3B\Qwen3.6-35B-A3B-Q4_K_M-verified.gguf`
- Embedding Model: `D:\RYOMA-AI\Models\Qwen3-Embedding-0.6B\Qwen3-Embedding-0.6B-Q8_0.gguf`
- Runtime Log 및 PID 파일: `D:\RYOMA-AI\runtime`
- Asset Agent 인증 정보: `%LOCALAPPDATA%\CRAI\asset-agent.json`

워크스테이션 Launcher 설정에서 확인된 로컬 서비스 Endpoint입니다.

| Service | 로컬 Endpoint | 용도 |
|---|---|---|
| Generation Runtime | `http://127.0.0.1:8081` | llama.cpp를 통한 Qwen3.6-35B-A3B (현재 워크스테이션 선택 모델) |
| Embedding Runtime | `http://127.0.0.1:8082` | Qwen3-Embedding-0.6B |
| Backend | `http://127.0.0.1:8080` | CRAI API |
| Frontend Dev Server | `http://127.0.0.1:5173` | Vite 개발 UI |

다음 Generation Runtime 설정은 **마지막으로 기록된 Launcher 값**이며, 현재 실행 중인 프로세스를 실시간으로 조회한 값이 아닙니다. Context Size 8192, GPU Layer 99, Vulkan Device `Vulkan1`, CPU 상주 MoE Weight(`--cpu-moe`), Reasoning Budget 1024 Token입니다. Embedding Runtime의 마지막 기록값은 Context Size 8192, GPU Layer 99, `--embedding`, `--pooling last`입니다. 이 값에 의존하기 전에 실제 실행 중인 서버 설정을 확인하세요.

실제 Generation Runtime 속성(유효 Context Window 포함)은 다음 명령어로 확인할 수 있습니다.

```powershell
$props = Invoke-RestMethod -Method Get -Uri "http://127.0.0.1:8081/props"
$props.default_generation_settings | Format-List *
$props | ConvertTo-Json -Depth 10
```

`/props` 응답은 `n_ctx`와 같은 Runtime 보고 설정을 확인하는 데 사용합니다. 다만 모든 Launcher 인자를 노출하지는 않을 수 있습니다. `--cpu-moe`, Vulkan Device 선택 및 기타 프로세스 인자는 실행 중인 프로세스의 Command Line에서 확인하세요.

```powershell
Get-CimInstance Win32_Process -Filter "Name = 'llama-server.exe'" |
    Select-Object ProcessId, CommandLine |
    Format-List
```

Windows 사용자/시스템 환경 변수에서 다음 값을 설정하거나 확인하세요. 개인 컴퓨터 정보, 인증 정보, API Key 또는 Secret이 포함된 Model 경로를 Commit하지 마세요.

```powershell
$env:CRAI_HOME
$env:CRAI_MODEL
$env:CRAI_HOST
$env:CRAI_PORT
```

확인된 값은 `CRAI_HOME=D:\RYOMA-AI`, `CRAI_HOST=127.0.0.1`, `CRAI_PORT=8081`입니다. `CRAI_MODEL`은 위에 표시된 Qwen3.6-35B-A3B GGUF 파일을 가리켜야 합니다.

Frontend의 Active Model Panel은 Backend Runtime Status API에서 Model Name, Quantization, File Format, Context Size를 읽습니다. Backend는 llama.cpp의 `GET /props`에서 해당 값을 가져옵니다. 값을 확인할 수 없는 경우 임의의 Model 정보로 대체하지 않고 unknown으로 표시합니다. 전체 Model 경로는 UI에 노출하지 않습니다.

## Repository 루트에서 빌드 및 검증

Windows PowerShell을 열고 Repository 체크아웃 경로로 이동합니다.

```powershell
Set-Location D:\SaveProject\AI\CRAI
```

### 1. Backend (Rust)

Backend Manifest와 Lockfile은 `backend\`에 있습니다.

```powershell
Set-Location .\backend

# 로컬 Cargo Cache에서 의존성을 확인하고 Compile Check를 수행합니다.
cargo check --offline

# Test를 실행하고 최적화된 Windows 실행 파일을 빌드합니다.
cargo test --locked
cargo build --release --locked

Set-Location ..
```

예상 Release 실행 파일:

```text
backend\target\release\crai-backend.exe
```

이전 체크아웃에서 기록된 Lockfile Warning은 더 이상 현재 상태로 간주하지 않습니다. 위의 `--locked` 명령어로 체크인된 Lockfile을 검증하세요. 의존성 변경을 숨기기 위해 `Cargo.lock`을 삭제하거나 `--locked`를 우회하지 마세요.

### 2. Frontend (React + TypeScript + Vite)

`frontend/package-lock.json`이 Repository에 포함되어 있으므로 재현 가능한 설치를 위해 `npm ci`를 사용하세요.

```powershell
Set-Location D:\SaveProject\AI\CRAI\frontend
npm ci
npm run build
npm run lint
```

Build Script는 TypeScript Project Compilation을 실행한 다음 Vite Production Bundling을 수행합니다. Dev Server는 `frontend/crai-web.ps1`로 시작하며 `127.0.0.1:5173`에서만 Listen합니다.

### 3. Windows Asset Agent

Helper Script는 `BLENDER_EXE`, 일반적인 Program Files 설치 경로 또는 `PATH`에서 Blender를 탐지한 다음 최적화된 Rust 실행 파일을 빌드합니다.

```powershell
Set-Location D:\SaveProject\AI\CRAI
.\asset-agent\build-agent.ps1
```

예상 실행 파일:

```text
asset-agent\target\release\crai-asset-agent.exe
```

Windows 워크스테이션에서는 2026-11-20에 이 실행 파일을 정상적으로 빌드했으며, 위에 기재된 경로에서 Blender 5.0.1을 탐지했습니다.

Asset Studio에서 생성한 일회용 Code를 사용해 Agent를 CRAI HTTPS Backend에 Pairing합니다.

```powershell
.\asset-agent\target\release\crai-asset-agent.exe pair https://YOUR-CRAI-HOST
.\asset-agent\target\release\crai-asset-agent.exe run
```

Pairing 이후 Repository Script를 사용해 로컬 Credential 파일을 보호하세요.

```powershell
.\asset-agent\secure-agent-config.ps1
```

Agent는 로컬 Windows Process이며 OS Sandbox가 아닙니다. 전용 Working Directory만 등록하고, [asset-agent/README.md](asset-agent/README.md)에 설명된 신뢰할 수 있는 Private Access/Reverse Proxy 경계 뒤에 Backend를 유지하세요.

## CRAI 로컬 실행

### 통합 워크스테이션 Launcher

워크스테이션에는 다음 경로에 PowerShell Launcher가 설치되어 있습니다.

```text
D:\RYOMA-AI\bin\crai.ps1
```

`crai` 명령어는 로컬 PowerShell Profile을 통해 사용할 수 있습니다. Launcher가 지원하는 Action과 Service Selector는 다음과 같습니다.

- Action: `start`, `stop`, `restart`, `status`, `logs`
- Service: `runtime`, `backend`, `web`, `all`

일반적인 실행 명령어:

```powershell
crai start
crai status
crai logs
crai stop
```

다음과 같이 특정 Service를 선택할 수도 있습니다.

```powershell
crai start backend
crai start web
crai restart runtime
crai logs backend
```

**중요: Launcher와 Repository의 경로 경계**

`D:\RYOMA-AI\bin\crai.ps1` 및 PowerShell Profile은 해당 컴퓨터에만 존재하는 로컬 파일이며 현재 이 Repository에서 추적하지 않습니다. 이전에 수집한 Launcher 버전은 Project Directory를 `D:\SaveProject\AI`로 하드코딩했지만, 현재 Build에 사용하는 체크아웃 경로는 `D:\SaveProject\AI\CRAI`입니다. `crai start`에 의존하기 전에 설치된 Launcher의 Project 경로가 현재 체크아웃을 가리키는지 확인하세요. 그렇지 않으면 이전 Directory의 Binary/Script를 실행할 수 있습니다. Repository에 포함된 `frontend/crai-web.ps1`은 추적 대상이며 `$PSScriptRoot`를 사용해 자체 Project Directory를 확인합니다.

### Frontend만 시작/중지/상태 확인

Repository에 포함된 Frontend Helper를 PowerShell에서 직접 사용할 수 있습니다.

```powershell
Set-Location D:\SaveProject\AI\CRAI\frontend
.\crai-web.ps1 start
.\crai-web.ps1 status
.\crai-web.ps1 stop
```

이 Script는 `npm run dev -- --host 127.0.0.1 --port 5173 --strictPort`를 실행하고, Log/PID 파일을 `$env:CRAI_HOME\runtime` 아래에 기록합니다. `CRAI_HOME`이 설정되지 않았다면 `D:\RYOMA-AI\runtime`을 사용하며, HTTP Readiness Check도 수행합니다.

### Backend 직접 실행 (진단용)

빌드 이후 Foreground에서 진단하려면 다음 명령어를 사용합니다.

```powershell
Set-Location D:\SaveProject\AI\CRAI\backend
.\target\release\crai-backend.exe
```

일반적인 Multi-Service 운영에서는 Repository 경로를 검증한 뒤 통합 Launcher를 사용하세요.

## Windows Backend Runtime Endpoint 복구

Backend는 Process Environment에서 `CRAI_RUNTIME_URL`을 읽습니다. Compile 시 기본값은 `http://127.0.0.1:8081`이지만, 이전 NSSM Service-Level Environment 항목이 이 값을 덮어써 UI에 이전 Port(예: 8083)가 표시될 수 있습니다. Frontend는 설정된 Endpoint가 올바르다고 가정하지 않고, 실행 중인 Backend API가 반환하는 Endpoint를 의도적으로 표시합니다.

이 변경 사항을 Pull한 뒤 Repository에서 관리자 권한 PowerShell을 열고 다음 명령어를 실행하세요.

```powershell
.\scripts\Set-CraiRuntimeEndpoint.ps1
```

이 Script는 `CRAI-Backend` NSSM의 `AppEnvironmentExtra` Registry Value에서 `CRAI_RUNTIME_URL` 항목만 수정하고, 다른 Service Environment 항목은 보존하며, Machine-Level Variable을 설정합니다. 별도 요청이 없다면 Service를 재시작하지 않습니다. 즉시 적용하려면 다음 명령어를 사용하세요.

```powershell
.\scripts\Set-CraiRuntimeEndpoint.ps1 -RestartBackend
```

이후 다음 명령어로 확인합니다.

```powershell
Invoke-RestMethod http://127.0.0.1:8080/api/runtime/status | ConvertTo-Json -Depth 5
```

응답에는 `runtime_url: http://127.0.0.1:8081`과 실행 중인 llama.cpp `/props` Endpoint에서 가져온 Model Metadata가 표시되어야 합니다. Model Field가 계속 null이면 `http://127.0.0.1:8081/props`를 직접 확인하세요. Environment Panel은 Backend가 Port 8081이 아닌 Generation Runtime Endpoint를 보고할 때 경고합니다.

## Log 및 문제 해결

로컬 Runtime Directory는 `D:\RYOMA-AI\runtime`입니다. 확인된 Log 이름은 다음과 같습니다.

- `crai-server.log` / `crai-server-error.log`
- `crai-backend.log` / `crai-backend-error.log`
- `crai-web.log` / `crai-web-error.log`

Process를 수동으로 종료하기 전에 `crai status`와 관련 Error Log를 확인하세요. Launcher는 관리 대상 PID를 검증하고 관련 없는 Process의 종료를 거부합니다. Port 또는 실행 파일 이름만으로 Process를 강제 종료해 이 보호 기능을 우회하지 마세요.

## Windows PowerShell 스크립트 문법 검사

Updater를 실행하기 전에 Windows PowerShell 5.1 Parser로 문법만 검사할 수 있다. 이 검사는 Git 업데이트, 테스트, GitLab 로그 업로드를 수행하지 않는다.

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\Test-UpdateCRAI.ps1
```

`[SYNTAX-PASS]`가 출력된 경우에만 Updater를 실행한다. 문법 오류가 있으면 파일명, 줄, 열 및 Parser 오류를 출력하고 종료한다.

## Windows Updater 사용 및 GitLab 로그 업로드

`Update-CRAI.ps1`은 실행할 때마다 먼저 원격 `master`를 가져와 로컬 `master`를 Fast-forward로 업데이트한 뒤 선택적 검증을 수행한다. 로그 업로드나 검증 단계의 실패가 이미 완료된 Repository 업데이트를 되돌리지는 않는다.

```powershell
# 선택 가능한 검증 항목
.\Update-CRAI.ps1 -ListTests

# Backend Unit Tests만 실행
.\Update-CRAI.ps1 -Test BackendUnit

# 여러 검증 실행
.\Update-CRAI.ps1 -Test BackendUnit,FrontendBuild

# 전체 검증
.\Update-CRAI.ps1 -Test All

# 업데이트만 수행하고 테스트는 생략
.\Update-CRAI.ps1 -UpdateOnly

```

지원하는 테스트 이름: `BackendFormat`, `BackendDependencyRefresh`, `BackendUnit`, `BackendRelease`, `AssetPython`, `AssetRustFormat`, `AssetRustTest`, `AssetRustCheck`, `FrontendInstall`, `FrontendLint`, `FrontendBuild`.

Updater 로그는 로컬 `%LOCALAPPDATA%\CRAI\logs`에 보존한다. GitLab 로그 업로드가 설정된 경우 `update-logs/` 경로에 별도 Commit으로 게시한다. 로그 업로드 실패는 경고로만 처리하며 Repository 업데이트 결과를 실패로 바꾸지 않는다. 필요한 환경 변수는 다음과 같다.

- `CRAI_GITLAB_TOKEN`: GitLab Personal Access Token. Repository Commits API 쓰기에는 `api` scope가 필요하다.
- `CRAI_GITLAB_PROJECT`: 기본값 `jim186918/CRAI`
- `CRAI_GITLAB_BRANCH`: 기본값 `master`; Updater는 다른 Branch로의 게시를 거부한다.
- `CRAI_GITLAB_API_URL`: 기본값 `https://gitlab.com/api/v4`

로그 게시 전 Token Identity와 대상 Branch의 Push 가능 여부를 API로 사전 확인한다. 인증 실패, Branch 권한 부족, Commit API 오류가 발생해도 로컬 로그를 삭제하지 않는다. Token 값은 Transcript나 Diagnostics에 기록하지 않는다. 로그에는 로컬 경로와 시스템 진단 정보가 포함될 수 있으므로 외부 공유 전 민감정보를 확인한다.

일반 기능 변경은 GitLab CI 검증을 수행한다. 자동 생성된 진단 로그 Commit은 Pipeline을 불필요하게 실행하지 않도록 `[skip ci]`를 사용한다.

## 현재 워크스테이션 검증 기록

마지막 기록일: 2026-11-20

| 검증 항목 | 결과 |
|---|---|
| Asset Agent Release Build | **통과**; Blender 5.0.1 자동 탐지 |
| Backend `cargo check --offline` | **통과**; Package 24개 확인, 치명적이지 않은 dead-code Warning 5개 |
| Backend `cargo test --locked` | **현재 HEAD에서 미검증**; 이번 세션에서 실행하지 않음 |
| Backend `cargo build --release --locked` | **현재 HEAD에서 미검증**; 이번 세션에서 실행하지 않음 |
| Backend `cargo fmt -- --check` | **2026-11-20 실패**; 현재 HEAD에서 전체 Formatting을 다시 실행하지 않음 |
| Frontend `npm ci` / `npm run build` / `npm run lint` | **현재 HEAD에서 미검증**; 이번 세션에서 실행하지 않음 |

실행하지 않은 Test를 통과한 것으로 해석하지 마세요. 새로운 명령어 실행 결과가 확보되면 이 표를 갱신하세요.

## Windows에서 Knowledge 데이터 드라이브 구성

CRAI Home은 `D:\RYOMA-AI`로 통합되어 있습니다. Runtime Binary, GGUF Model, Configuration, Log, Application Data 및 Knowledge Library를 이 Root 아래에 유지하세요. 별도의 Data Drive가 명시적으로 필요한 경우 Knowledge 전용 Environment Variable을 계속 사용할 수 있습니다. Backend가 읽는 Service Environment Variable은 다음과 같습니다.

- `CRAI_KNOWLEDGE_DIR`: Knowledge 저장소 Root. `Sources`, `Catalog`, `Chunks`, `Generations` 등을 포함합니다.
- `CRAI_KNOWLEDGE_SOURCE_DIR`: 문서 Source Directory. 기본값은 `<CRAI_KNOWLEDGE_DIR>\Sources`입니다.

현재 워크스테이션에서 확인된 Data Root는 `D:\RYOMA-AI\Knowledge`입니다. Repository를 Pull한 뒤 관리자 권한 PowerShell에서 다음 명령어를 실행하세요.

```powershell
Set-Location D:\SaveProject\AI\CRAI
.\scripts\Set-CraiKnowledgePaths.ps1 -KnowledgeRoot 'D:\RYOMA-AI\Knowledge' -RestartBackend
```

Script는 Root를 검증하고 Backend NSSM Environment를 변경하기 전에 Sources Tree에 파일이 있는지 확인합니다. Root, Sources, Catalog 경로를 명시적으로 설정하므로 오래된 Catalog Override가 Scanner 출력을 다른 Drive로 돌리는 일을 방지합니다. 다른 NSSM Environment 항목은 보존하며 Knowledge Data를 복사, 이동 또는 삭제하지 않습니다. `-RestartBackend`를 지정한 경우에만 CRAI-Backend를 재시작합니다.

다음 명령어로 실제 적용된 경로를 확인하세요.

```powershell
Invoke-RestMethod http://127.0.0.1:8080/api/knowledge/pipeline/status |
    ConvertTo-Json -Depth 5
```


---

## Knowledge 문서 수집 및 Sync 진행 현황

> 기준일: 2026-11-26  
> Knowledge Root: `D:\RYOMA-AI\Knowledge`  
> Source Root: `D:\RYOMA-AI\Knowledge\Sources`

### 문서 수집 및 Source 정리: 완료

**2026-11-30 기준 최신 Inventory 결과**

| 항목 | 결과 |
|---|---:|
| 전체 파일 | **351,069** |
| Inventory 오류 | **0** |
| Skipped | **0** |
| General | 330,316 |
| Asset | 17,225 |
| Shared | 3,528 |
| 신규 Source 저장소 | **10/10 성공, 0 실패** |

이전 Inventory 327,098개에서 신규 Source 반영 후 23,971개 증가했다. 이 수치는 파일 Inventory 기준이며, 모든 파일이 텍스트 Extraction 및 검색에 사용 가능하다는 의미는 아니다. 확장자, 바이너리 여부, Extractor 지원 여부에 따라 실제 처리 가능한 문서 수와 Chunk 수는 달라진다.

현재 Source 분류는 다음과 같다.

- **General:** Assembly, Cpp, Engineering, General, Linux, Network, Rust, Security, SystemSoftware, Windows
- **Asset:** Asset, Bevy, Blender, Character-Creation, Fyrox, Game-Development
- **Shared:** Graphics, Shared

이번에 추가한 공식/기술 Source 저장소:

| 분류 | Source | 저장 위치 |
|---|---|---|
| Asset | Blender Manual selected content | `Sources/Blender/Blender-Manual-Selected` |
| Asset | Bevy Website | `Sources/Bevy/Bevy-Website` |
| Asset | Fyrox Book | `Sources/Fyrox/Fyrox-Book` |
| Asset | Khronos glTF | `Sources/Asset/Khronos-glTF` |
| Shared | Khronos Vulkan Guide | `Sources/Graphics/Khronos-Vulkan-Guide` |
| General | CP-Algorithms | `Sources/Engineering/CP-Algorithms` |
| General | C++ Core Guidelines | `Sources/Cpp/CppCoreGuidelines` |
| General | The Rust Book | `Sources/Rust/Rust-Book` |
| General | Windows Driver Samples | `Sources/Windows/Windows-Driver-Samples` |
| General | Linux Kernel Documentation | `Sources/Linux/Linux-Kernel-Documentation` |

위 결과는 Source 다운로드/배치 및 Inventory 완료를 의미한다. Knowledge Pipeline의 Incremental Sync, Extraction, Chunking, Embedding 및 Retrieval 반영은 별도 검증이 필요하며 아직 완료로 간주하지 않는다.

### 남은 Knowledge 작업: Incremental Sync 및 검증

**상태: 미완료.** 다음 운영 작업은 전체 Rebuild가 아니라 Incremental Sync다. 현재 Source를 Catalog와 비교해 신규/변경 파일만 처리하고 기존 Generation과 Embedding을 보존하는 것이 목표다.

| 순서 | 작업 | 완료 조건 |
|---|---|---|
| 1 | 사전 상태 확인 및 백업 | Active Generation, Catalog, Chunk/Embedding 저장소, Checkpoint 및 현재 오류 수 기록 |
| 2 | Scanner/Catalog 확인 | 신규 Source 10개가 인식되고 신규·변경·미변경 파일 수가 예상과 일치 |
| 3 | Incremental Sync 실행 | 기존 Generation을 삭제/초기화하지 않고 신규·변경 파일만 처리 |
| 4 | Pipeline 단계 검증 | Extractor, Chunker, Embedding, Deduplication의 성공/실패/재사용 수 기록 |
| 5 | Checkpoint/Recovery 검증 | 중단 후 재시작 시 완료된 작업을 재사용하고 중복 처리하지 않음 |
| 6 | Generation Publish 검증 | 새 Generation 활성화 후 Backend 재시작에도 Active Generation과 검색이 유지됨 |
| 7 | Retrieval 검증 | 신규 Source에서 실제 검색 가능한 결과가 반환되고 Provenance가 원본 문서까지 연결됨 |

Sync 전후에 최소한 다음 지표를 보존한다.

- scanned, added, modified, unchanged, deleted
- extracted, extraction_failed, chunks_created
- embeddings_created, embeddings_reused, deduplicated
- checkpoint/resume 결과, generation ID, publish/rollback 상태
- 단계별 소요 시간, CPU/Memory Peak, 오류 및 재시도 수

**운영 안전 원칙**

- Full Rebuild, Index 삭제, Generation 초기화는 실행하지 않는다.
- 기존 Knowledge Root 및 Source 파일을 이동/삭제하지 않는다.
- 먼저 현재 Pipeline Status와 Active Generation을 기록한다.
- 무변경 Sync를 반복해 Extraction/Embedding이 불필요하게 다시 실행되지 않는지 확인한다.
- Sync 실패 시 Checkpoint와 기존 Active Generation을 보존하고 원인 확인 후 재개한다.
- Inventory 파일 수와 실제 Extracted Document/Chunk/Embedding 수를 서로 다른 지표로 취급한다.

상태 확인:

```powershell
Invoke-RestMethod -Uri 'http://127.0.0.1:8080/api/knowledge/pipeline/status' |
    ConvertTo-Json -Depth 8
```

Sync 완료는 파일 수 증가만으로 판정하지 않는다. Generation Publish, 재시작 복구, 검색 결과 및 Provenance까지 확인해야 한다.

### Vector Retrieval 검증 기준

- Embedding Endpoint, Provider Model ID, Retriever Model ID 및 ANN Model ID 일치
- Chunk ID 및 Content/Model Identity 기반 Embedding 재사용
- Active Generation과 ANN Artifact 연결 및 Checksum
- Exact Search와 HNSW 결과 비교
- Recall@K, Precision@K, MRR/nDCG
- Hybrid Lexical/Vector Search 결합 품질
- Backend 재시작 후 ANN Artifact 복구 및 지속성
- p50/p95/p99 Latency, Throughput, Index Build Time, Artifact Size, Peak Memory

Smoke Test:

```powershell
Set-Location D:\SaveProject\AI\CRAI
.\backend\evaluation\verify-vector-retrieval.ps1 -BaseUrl http://127.0.0.1:8080 -Query "Rust memory layout and cache locality"
```

이 검사는 Production Retrieval 연결 여부를 확인하는 Smoke Test다. 검색 품질 측정은 별도 Evaluation Dataset으로 수행한다. 상세 기준은 [Vector Retrieval Research](engineering/VECTOR_RETRIEVAL_RESEARCH.md)를 따른다.

### 계속 진행하는 개발 로드맵

Knowledge 수집은 일회성 기반 작업으로 마감하지만 CRAI 기능 개발은 계속 진행한다. DAG Execution Scheduler, Multi-Agent 협업, Self-Repair Policy Engine, Asset Agent E2E, Game Development E2E, Project Engineering 및 Persistent Experience Memory는 별도 기능 로드맵에서 계속 추적한다.


## Knowledge Intelligence & Advanced Reasoning Roadmap

CRAI의 Knowledge Base와 Answer Engine을 단순한 RAG + LLM 조합에서 **Evidence-Driven Knowledge & Reasoning Platform**으로 발전시키기 위한 장기 설계다.

- [Knowledge Intelligence Layer 및 Advanced Reasoning & Generation 설계/로드맵](docs/knowledge/KNOWLEDGE_INTELLIGENCE_ROADMAP.md)

이 로드맵은 기존 KB/Answer 기능을 대체하지 않고 확장한다. 현재 구현 상태와 제안 상태를 구분하며, 문서에 계획된 기능을 이미 구현된 기능으로 간주하지 않는다.

**개발 원칙:** Provenance와 Evidence를 먼저 확보하고, 기존 Generation Publish/Rollback 및 Incremental Sync를 보존한다. 파생 지식은 원본과 처리기 버전에 연결하고 변경 영향 범위만 재생성한다. Query/Answer 기능은 Evaluation Harness의 정량 결과로 개선 여부를 판정한다.

<!-- knowledge-published-generation-recovery-policy -->
