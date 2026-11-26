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

## 로컬 작업 체크리스트: Knowledge 수집 및 LLM별 동기화

> 기준일: 2026-11-26  
> 작업 위치: Windows 로컬 PC  
> Knowledge Root: D:\RYOMA-AI\Knowledge  
> Source Root: D:\RYOMA-AI\Knowledge\Sources

이 절은 GitLab 문서 수정으로 끝나는 작업이 아니라, 로컬 PC에서 실제 파일과 Runtime을 확인하고 수행해야 하는 작업 목록이다. 완료 표시는 명령 실행 결과, 파일/Manifest, API 응답 또는 로그로 확인한 뒤에만 변경한다.

### 작업 원칙

- General Knowledge와 Asset Knowledge를 논리적으로 분리하고, 각 영역의 문서 분류·검토에 사용할 LLM을 구분한다.
- **General / Engineering Knowledge 담당은 Qwen Runtime**이다.
- **Asset / Graphics Knowledge 담당은 Gemma 3 4B IT Runtime**이다. Asset 자료의 주제 분류와 정리 작업은 Gemma 3가 연결된 뒤 Assistant가 수행한다.
- Embedding은 생성 LLM과 별도 역할이다. 현재 구성 기준 Embedding Runtime은 Qwen3-Embedding-0.6B이며 127.0.0.1:8082를 사용한다. Qwen 또는 Gemma를 분류에 사용한다고 해서 Embedding Model까지 자동으로 바뀌는 것은 아니다.
- Knowledge 수집 후에는 우선 Incremental Sync만 수행한다. 기존 Knowledge Generation을 보존해야 하므로 이 작업에서 Full Rebuild를 실행하지 않는다.
- 다운로드된 파일이 있다는 사실과 CRAI Knowledge Index에 반영되었다는 사실을 구분한다. Scanner, Extractor, Chunker, Embedding 및 Generation 활성화 결과까지 확인해야 Sync 완료다.

### 1. 로컬 수집 자료 현황부터 확인

2026-11-25 로컬 실행 결과로 확인된 Engineering 저장소는 다음 6개다.

| 자료 | 로컬 경로 | 상태 |
|---|---|---|
| Rust Performance Book | Sources\Engineering\Rust-Performance-Book | 다운로드 완료 |
| Rust Reference | Sources\Engineering\Rust-Reference | 다운로드 완료 |
| Rustonomicon | Sources\Engineering\Rustonomicon | 다운로드 완료 |
| Criterion | Sources\Engineering\Criterion | 다운로드 완료 |
| Blender Manual | Sources\Engineering\Blender-Manual | 다운로드 완료 |
| glTF Specification | Sources\Engineering\glTF-Specification | 다운로드 완료 |

전체 경로는 D:\RYOMA-AI\Knowledge\Sources\Engineering\ 이다. 각 저장소의 upstream commit SHA도 다운로드 실행 과정에서 확인했다. 다만 현재 파일 수, 실제 체크아웃 상태, 생성된 Source Manifest 및 CRAI Index 반영 여부는 다시 점검해야 한다.

**Bevy 자료는 별도 상태다.** 2026-11-25 Bevy v0.20.1 수집은 GitHub API 404로 실패했고, 해당 실행에서는 Knowledge Sync 단계까지 도달하지 못했다. Collector 수정은 저장소에 반영되어 있으므로 다음 경로로 재실행하고 Manifest를 확인한다.

~~~powershell
Set-Location D:\SaveProject\AI\CRAI
.\scripts\Download-BevyKnowledge.ps1 -Version v0.20.1
~~~

예상 목적지:

~~~text
D:\RYOMA-AI\Knowledge\Sources\Bevy\0.20.1
~~~

Asset 전용 수집 스크립트의 대상은 아래와 같다. 다만 2026-11-25 실행 완료 근거는 아직 확인되지 않았으므로, 기존 파일과 Manifest를 먼저 검사하고 없는 자료만 수집한다.

| 분류 | 수집 스크립트가 준비한 자료 | 목적지 |
|---|---|---|
| Blender | Blender Manual RST/Sphinx Source | Sources\Blender\blender-manual |
| Character Creation | MPFB2 Source 및 기술 문서 | Sources\Character-Creation\mpfb2-source |
| Bevy | 3D, Animation, Asset, glTF 예제 및 관련 Crate | Sources\Bevy\bevy |
| Blender API | Blender Python API 5.0 ZIP 및 압축 해제 HTML | Assets\Blender |
| MPFB Asset Packs | System Assets, Hair 01, Poses 01, Faceunits 01, Visemes 01/02 | Assets\Character-Creation\MPFB-AssetPacks |
| Blender Production Samples | 수동 선택한 Blender Studio 자료의 출처 기록 | Assets\Blender\Production-Samples |

확인 명령:

~~~powershell
$root = 'D:\RYOMA-AI\Knowledge'
Get-ChildItem "$root\Sources" -Directory -Recurse | Select-Object FullName
Get-ChildItem $root -File -Recurse -Include '*MANIFEST*','*SOURCE_INDEX*' | Select-Object FullName, Length, LastWriteTime
~~~

바이너리 ZIP, HTML API Bundle, 모델, 텍스처 및 Blender 프로젝트는 현재 텍스트 수집 파이프라인에서 자동으로 검색 가능한 문서라고 간주하지 않는다. Sources와 Assets를 구분하고, 실제 Extractor 지원 여부를 확인한다.

### 2. Runtime 및 모델 파일 상태 확인

- [ ] General Runtime이 Qwen 모델을 사용하고 있는지 확인한다.
- [ ] Asset/Vision Runtime에 Gemma 3 4B IT Q4_K_M과 mmproj-model-f16.gguf를 연결한다.
- [ ] Gemma 파일은 Hugging Face Cache에 다운로드된 상태와 Router가 참조하는 Model Directory에 배치된 상태를 구분한다.
- [ ] Router의 모델 ID와 Image Modality를 확인한다.
- [ ] General 요청은 Qwen으로, Asset 분류/검토 요청은 Gemma로 전달되는지 각각 확인한다.
- [ ] Embedding Runtime의 Provider Model ID가 Qwen3-Embedding-0.6B로 정상 보고되는지 확인한다.

Gemma 3는 2026-11-25 다운로드 및 단독 실행 로그가 확인되었다. 다만 Hugging Face Cache에 파일이 있다는 사실만으로 CRAI Router 등록, Backend 연결 또는 실제 이미지 요청 성공을 의미하지 않는다. 상세 명령과 검증 항목은 [로컬 Runtime 운영 가이드](engineering/LOCAL_RUNTIME_GUIDE_KO.md)를 따른다.

### 3. General Knowledge: Qwen 담당

General / Engineering 영역은 Qwen을 담당 LLM으로 사용해 수집 자료를 검토하고 동기화한다.

주요 대상:
- Rust Performance Book
- Rust Reference
- Rustonomicon
- Criterion
- 시스템 프로그래밍 및 일반 Engineering Reference

진행 순서:

- [ ] Source Root와 6개 저장소의 파일/Commit 상태를 확인한다.
- [ ] Engineering Source Manifest와 Source Index가 최신 수집 결과를 반영하는지 확인한다.
- [ ] Bevy를 별도 버전 경로에 수집하고, 프로젝트의 실제 Bevy 버전과 호환성을 확인한다.
- [ ] Qwen General Runtime이 정상 응답하는지 확인한다.
- [ ] Incremental Knowledge Sync를 실행한다.
- [ ] Sync 결과에서 scanned, added, modified, unchanged, deleted 파일 수를 기록한다.
- [ ] 추출 문서, Chunk 수, Embedding 생성/재사용 수, 활성 Generation ID를 기록한다.
- [ ] Rust Reference 등 고유 문구를 사용해 Knowledge Search 결과를 확인한다.

Engineering 자료 다운로드:

~~~powershell
Set-Location D:\SaveProject\AI\CRAI
.\scripts\Download-EngineeringKnowledge.ps1
~~~

Bevy를 포함할 때는 프로젝트 버전을 확인한 뒤 명시적으로 지정한다.

~~~powershell
.\scripts\Download-EngineeringKnowledge.ps1 -IncludeBevy -BevyVersion v0.20.1
~~~

다운로드와 Sync를 한 번에 실행하기보다, 우선 다운로드 결과와 Manifest를 검토하고 Sync를 별도로 실행해 각 단계의 결과를 구분해 기록한다.

### 4. Asset Knowledge: Gemma 3 담당

Asset / Graphics 영역은 Gemma 3 4B IT를 담당 LLM으로 사용한다. Asset 자료의 주제 분류, 자료 간 관계 정리 및 Asset Knowledge 구성은 Assistant가 Gemma Runtime을 통해 수행할 작업이다.

분류 대상 후보:
- Blender Manual 및 Blender Python API Reference
- glTF 2.0 Specification
- MPFB2 Source와 Character Creation 문서
- Rigging, Armature, Weight Painting, Facial Animation 자료
- Bevy Asset, glTF, Animation, Scene 관련 Source와 Examples
- 라이선스 확인이 끝난 Blender Studio Production Reference

진행 순서:

- [ ] Asset 수집 스크립트 실행 여부와 실제 파일을 확인한다.
- [ ] 이미 받은 자료는 중복 다운로드하지 않는다.
- [ ] Source URL, 버전/Commit, 수집일, 라이선스 및 SHA-256 정보를 확인한다.
- [ ] 텍스트/소스 문서와 바이너리 Asset을 분리한다.
- [ ] Gemma 3 Runtime 연결 및 일반 텍스트 분류 요청을 검증한다.
- [ ] Assistant가 Asset 문서를 주제별로 분류하고, 중복/버전 차이/프로젝트 적용 범위를 검토한다.
- [ ] 분류 결과와 원본 Source 사이의 추적 관계를 보존한다.
- [ ] Asset Knowledge에 대한 Incremental Sync를 실행한다.
- [ ] 검색 결과가 Blender, glTF, Character, Rigging, Bevy Asset 등 의도한 영역으로 구분되는지 확인한다.

수집 스크립트:

~~~powershell
Set-Location D:\SaveProject\AI\CRAI
.\scripts\Download-AssetKnowledge.ps1
~~~

이 스크립트는 기본적으로 D:\RYOMA-AI\Knowledge를 대상으로 한다. -Force는 기존 ZIP을 다시 다운로드하므로, 기존 파일을 확인하지 않은 상태에서 사용하지 않는다.

**분류와 Embedding은 서로 다른 작업이다.** Gemma 3를 Asset 자료 분류 담당으로 사용하더라도, 실제 벡터 생성은 현재 설정된 Embedding Provider가 수행한다. Asset 자료가 Gemma로 분류되었다는 사실만으로 Embedding 또는 Vector Search까지 완료된 것은 아니다.

### 5. KB Sync 결과 및 지속성 검증

General과 Asset의 각 Sync 결과를 따로 기록한다. 기존 Generation을 보호하기 위해 Incremental Sync만 사용하고, Full Rebuild는 별도 검토와 승인 없이 실행하지 않는다.

- [ ] 두 Knowledge 영역의 Source 경계와 담당 LLM을 확인한다.
- [ ] Sync 전후 Source 파일 수와 SHA-256 변경을 비교한다.
- [ ] 추가/수정/변경 없음/삭제 파일 수를 확인한다.
- [ ] Chunk 및 Embedding 생성/재사용 수를 확인한다.
- [ ] 활성 Generation ID와 Source Manifest를 기록한다.
- [ ] 고유 문구 검색으로 새 자료가 활성 Generation에서 검색되는지 확인한다.
- [ ] 같은 Incremental Sync를 반복해 불필요한 재처리가 발생하지 않는지 확인한다.
- [ ] Backend 재시작 후 Generation과 검색 결과가 유지되는지 확인한다.

Sync API:

~~~powershell
Invoke-RestMethod -Method Post -Uri 'http://127.0.0.1:8080/api/knowledge/sync' -TimeoutSec 0
~~~

상태 확인:

~~~powershell
Invoke-RestMethod -Uri 'http://127.0.0.1:8080/api/knowledge/pipeline/status' | ConvertTo-Json -Depth 8
~~~

Sync 응답의 success만 보지 말고 Generation ID, 처리 통계 및 오류를 함께 확인한다. 기존에 구축된 658,502개 Chunk 인덱스는 무조건 재생성하지 말고, Incremental 처리와 재사용 통계를 통해 보존 여부를 확인한다.

문서 Extraction 재개:
- 각 문서의 Chunk Artifact를 완전히 기록하고 디스크 flush한 뒤 `.resume/documents/{DocumentId}.json` Checkpoint를 원자적으로 기록한다.
- Resumable Staging 디렉터리는 Source Root, Sync Mode, Base Generation ID로 식별한다. 같은 작업 기반에서 재시작하면 동일한 `.resume-generation-*` 디렉터리를 이어 쓴다.
- 최종 Generation ID는 전체 Source Path와 SHA-256 Inventory Fingerprint로 결정한다. Source가 추가/삭제/수정되어도 Staging 디렉터리와 완료 Checkpoint는 유지하며, 개별 Source SHA-256이 달라진 문서만 다시 Extraction한다. 삭제된 문서는 새 Manifest에서 제외한다.
- Extraction 완료 후 Generation을 원자적으로 게시한다. 게시 직후 Backend가 종료되면 다음 Sync는 현재 Source Inventory와 게시된 Generation을 검증한 뒤 Extraction 결과를 재사용하고 Embedding 단계부터 이어간다.
- Resumable 및 이전 버전의 Staging은 자동 age-based cleanup으로 삭제하지 않는다. 저장 공간 정리는 별도 검증된 관리 작업으로 수행한다.

고성능 Sync 정책:
- PowerShell 호출은 `-TimeoutSec 0`으로 클라이언트 측 대기 제한을 두지 않는다.
- Knowledge Sync의 Embedding HTTP 요청에는 고정 Timeout을 적용하지 않는다. 연결 오류/응답 오류/HTTP 408·429·5xx는 최대 60초 간격으로 계속 재시도하고, 잘못된 요청 등 영구적인 HTTP 4xx는 즉시 실패시킨다. 전체 Sync의 취소와 재시작은 Checkpoint 기반으로 처리한다.
- Extraction/Chunking은 기본적으로 사용 가능한 논리 CPU 수만큼 병렬 Worker를 사용한다. `CRAI_KNOWLEDGE_WORKERS`로 Worker 수를 낮출 수 있으며, 지정값은 실제 논리 CPU 수를 넘지 않도록 제한한다.
- Embedding Batch는 128개에서 시작해 응답 시간이 짧으면 점진적으로 확대하고, 응답이 느려지면 축소한다. 기본 상한은 512개이며 `CRAI_EMBEDDING_BATCH_SIZE`로 상한을 지정할 수 있다(최대 512개). 현재 자동 조절은 요청 응답 시간 기반이며, OS 메모리 압력 기반 조절은 별도 구현·검증 과제다.
- Disk BM25의 SQLite Page Cache는 기본 64MiB이며 `CRAI_BM25_CACHE_MIB`로 8~256MiB 범위에서 조정한다. Query Connection별 캐시이므로 Connection 수를 곱한 최대 메모리 예산을 고려한다.
- 완료된 문서 Artifact는 이전 Generation에서 Source SHA-256이 일치하면 같은 볼륨의 Hard Link로 재사용하고, 지원되지 않는 파일시스템에서는 Copy로 fallback한다. 기존 Generation은 불변으로 취급한다.
- Incremental Sync에서 Active Generation의 Source Path와 SHA-256 Inventory가 완전히 일치하면 새 Generation을 만들지 않고 Active Generation을 그대로 반환한다. 따라서 무변경 Sync에서는 Artifact Link/Copy와 Aggregate 재생성을 수행하지 않는다.
- 신규 Document Artifact와 Aggregate는 임시 파일에 완전히 기록하고 durable flush한 뒤 원자적으로 게시한다.
- Document Manifest에 Artifact 크기, SHA-256, Validation Version을 저장한다. 신규 Artifact는 생성 시 Digest를 계산하고, 이전 버전 Artifact는 최초 1회 전체 구조 검증 후 캐시한다. 이후 매 Sync에서는 파일 크기를 확인하고, 7일마다 Artifact SHA-256 전체 Audit을 수행한다. 크기 불일치나 오래된 Manifest는 전체 구조 검증으로 fallback한다.
- Aggregate는 소비자가 요구하는 단일 `chunks.jsonl` 형식을 유지하되, JSON line 단위 재파싱 없이 Artifact 바이트를 스트리밍 복사한다. Retriever/Embedding이 개별 Artifact를 직접 읽도록 전환하기 전까지 Aggregate 전체 쓰기 I/O는 남는다.
- Incremental Sync의 Source Inventory Cache는 상대 경로별 파일 크기와 수정 시각이 동일하면 SHA-256을 재사용하고, 최대 7일마다 전체 Hash Audit을 수행한다. FullRebuild는 항상 전체 Hash를 다시 계산한다. `CRAI_KNOWLEDGE_FORCE_HASH=1`은 Incremental Sync에서도 캐시를 우회한다. 이 메타데이터 기반 캐시는 크기와 수정 시각을 의도적으로 보존한 파일 변경을 Audit 전까지 놓칠 수 있으므로, 강한 무결성이 필요한 작업에서는 Force Hash를 사용한다. Inventory 로그에 계산한 Hash와 재사용한 Hash 수를 각각 출력한다.
- Document Artifact는 Checkpoint를 게시하기 전에 개별 `sync_all()`로 내구성을 확보한다. Checkpoint JSON은 임시 파일에 기록하고 원자적으로 게시한 뒤 Append-only Journal에 완료 레코드를 남긴다. Journal은 32개 레코드마다 또는 Worker 종료 시 Group Commit(`sync_all()))한다. 재개 시 새 형식 Checkpoint는 Journal 레코드의 Source SHA-256, Artifact SHA-256, 크기가 모두 일치할 때만 신뢰한다. Journal 커밋이 유실되거나 Checkpoint가 불완전하면 해당 문서를 다시 처리한다.
- Sync 로그는 Inventory, Extraction, Validation, Aggregate 단계별 소요 시간을 출력한다.
- 완료된 Embedding은 Chunk ID와 Model ID 기준으로 재사용한다. Batch별 Embedding Checkpoint는 요청 완료 후 저장한다.
- 기존 Generation은 새 Generation 검증과 Retriever 준비가 끝날 때까지 활성 상태를 유지한다.

### 6. 마지막 작업: Vector Retrieval 연구 및 실측 검증

Vector Retrieval은 가장 마지막에 진행한다.

최근 Knowledge/Asset 자료와 Runtime 작업을 먼저 마무리한 뒤 Vector Retrieval을 검토한다. 구현 파일이 존재하거나 Unit Test가 통과했다는 사실만으로 Production Vector Search가 연결되었다고 판단하지 않는다.

마지막 검증 대상:
- Embedding Endpoint, Provider Model ID, Retriever Model ID, ANN Model ID 일치 여부
- Chunk ID 및 Content/Model Identity 기반 Embedding 재사용
- 활성 Generation과 ANN Artifact의 연결 및 Checksum
- Exact Search와 HNSW 결과 비교
- Recall@K, Precision@K, MRR/nDCG 등 검색 품질
- Hybrid Search의 Lexical/Vector 결과 결합
- Backend 재시작 후 ANN Artifact 복구 및 지속성
- p50/p95/p99 Latency, Throughput, Index Build Time, Artifact Size, Peak Memory

로컬 연결 Smoke Test:

~~~powershell
Set-Location D:\SaveProject\AI\CRAI
.\backend\evaluation\verify-vector-retrieval.ps1 -BaseUrl http://127.0.0.1:8080 -Query "Rust memory layout and cache locality"
~~~

이 검사는 Production Retrieval 연결 여부를 확인하는 Smoke Test다. Recall 품질 측정과 파라미터 조정은 별도 Evaluation Dataset을 사용한다. 상세 기준은 [Vector Retrieval Research](engineering/VECTOR_RETRIEVAL_RESEARCH.md)를 따른다.

**작업 순서 요약**

1. 기존 다운로드 자료와 Manifest 확인
2. Gemma 3 및 Qwen Runtime 연결 상태 확인
3. Qwen 담당 General Knowledge Sync
4. Gemma 3 담당 Asset Knowledge 분류 및 Sync
5. 두 Knowledge 영역의 검색/재시작/Incremental 재실행 검증
6. 마지막으로 Vector Retrieval 연결, 품질 및 성능 연구

각 항목은 실제 로컬 실행 결과를 확인한 뒤 체크한다. 다운로드 예정 자료, 실패한 수집, Sync 미실행, Vector 검증 미완료 상태를 완료로 표시하지 않는다.

<!-- knowledge-published-generation-recovery-policy -->
