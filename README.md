# CRAI

CRAI는 로컬 우선(local-first) 개인 엔지니어링 어시스턴트입니다. 이 저장소에는 Rust Backend, React/Vite Frontend, Windows Asset Agent가 포함되어 있습니다. 로컬 모델 Runtime과 통합 PowerShell Launcher는 `CRAI_HOME` 아래에 별도로 설치됩니다.

이 README는 저장소를 빌드, 테스트, 실행하는 일반적인 절차를 설명합니다. 환경별 설정값은 대상 컴퓨터에서 직접 확인하세요.
## Architecture Constitution (Authoritative)

> **이 절은 CRAI 전체 시스템의 저장소 책임과 데이터 수명주기를 정의하는 최상위 설계 기준이다.** Agent, LLM, Retrieval, Verification, Tool 및 Background Worker 구현은 이 계약을 따라야 한다. 아래 운영·구현 설명이 이 절과 충돌하면 오래된 구현을 정답으로 간주하지 말고 먼저 코드와 문서를 이 계약에 맞춘다.

설계 검토 결과와 실행 Identity, Workspace lifecycle, PostgreSQL/Elasticsearch consistency, isolation 및 failure-recovery 조건은 [Universal Ephemeral Cognitive Workspace Architecture Review](docs/architecture/universal-ephemeral-workspace-design-review.md)를 따른다. 이 승인은 설계 승인이지 전체 코드 이행 완료 선언은 아니다.

### 1. System goal

CRAI는 영구 데이터를 여러 검색 엔진에 복제하는 시스템이 아니다. PostgreSQL과 영구 Knowledge Artifact를 원본으로 유지하고, 각 실행에서 Agent와 LLM이 추론에 필요한 자료를 Elasticsearch의 격리된 Execution Workspace에 모아 협업·검색·추론·검증한 뒤 실행 종료와 함께 폐기하는 local-first Cognitive System이다.

기본 흐름:

`Request → Durable Execution Identity → Retrieval → Ephemeral Workspace → Agent/LLM Reasoning ↔ Workspace Retrieval → Verification → Durable Result Metadata → Workspace Cleanup`

**핵심 원칙: 추론에 필요한 실행 중 데이터는 Elasticsearch에 적재해 사용하고, 작업이 끝나면 삭제한다.** 이는 Agent뿐 아니라 Primary LLM, Planner, Reviewer, Tester, Tool/Research Agent 및 실행 중 생성되는 중간 산출물에도 동일하게 적용한다.

### 2. Storage ownership: strict boundaries

| Component | Owns | Must not own |
|---|---|---|
| **PostgreSQL** | 유일한 영구 도메인 저장소. User/Agent identity, Project, Execution/Task ID, 상태·lease·cancel, 권한, 영구 Knowledge/Evidence 메타데이터와 검증된 참조, Outbox, Recovery 상태, Telemetry, Navigation 및 영구 결과 메타데이터 | 실행 중 공유하는 prompt/context 본문, 검색 후보 묶음, Agent 간 작업 문서, 중간 추론·계획·문제·임시 evidence 본문, 임시 협업 결과 |
| **Elasticsearch** | **모든 Agent/LLM이 함께 사용하는 실행 단위 임시 Cognitive Workspace**. Retrieval 결과, 필요한 문서 조각, context material, 임시 evidence, reasoning, plans, problems, relationships, tool outputs, Agent handoff 및 reviewer/tester 결과 | 영구 도메인 원본, 영구 Knowledge/Vector Index, Navigation 권위 데이터, 장기 보존할 최종 기록 |
| **Local Storage** | 원본/파생 Knowledge 파일, Generation, immutable HNSW 및 검증된 Artifact | PostgreSQL이 소유하는 영구 도메인 상태의 독립 권위 사본 |
| **RAM** | 현재 단계에서 선택된 bounded context, 직렬화/검색 버퍼, 요청 로컬 객체 | 실행 전체의 무제한 기록 및 재시작 후 복구가 필요한 상태 |
| **GPU VRAM** | 모델 weight, inference KV cache 및 계산 중간값 | 영구 Knowledge/Agent Workspace 저장소 |

**PostgreSQL is the single source of truth for persistent domain data. Elasticsearch is the single shared working surface for ephemeral execution context.** PostgreSQL에는 실행을 재개·추적·정리하는 데 필요한 식별자와 제어 상태만 남긴다. Workspace 본문을 `details_json`, task row, JSON blob 또는 다른 PG 테이블에 복제하지 않는다.

LLM 자체가 Elasticsearch에 직접 접속해야 한다는 의미는 아니다. CRAI Backend/Agent가 Workspace에서 필요한 자료를 검색해 크기 제한이 적용된 context를 LLM에 전달하고, LLM/Agent의 중간 산출물은 다시 Workspace에 기록한다. 모델 prompt와 KV cache는 inference 동안 RAM/VRAM에 존재하며 영구 저장하지 않는다.

### 3. Universal execution workspace contract

- 모든 사용자 요청, Agent run, sub-agent task, reviewer/tester pass 및 background reasoning execution은 명시적인 `execution_id`와 `workspace_id`를 가져야 한다. 하위 실행은 parent execution과 연결한다.
- 각 workspace record는 `workspace_id`, `execution_id`, `record_kind`, timestamp 및 provenance/source reference를 포함한다.
- Architect, Planner, Developer, Researcher, Reviewer, Tester 등 모든 Agent role은 같은 execution workspace의 필요한 자료를 공유하되, record owner/role/stage 및 revision을 기록한다.
- LLM과 Agent는 전체 workspace를 prompt에 밀어 넣지 않는다. 검색·필터·ranking으로 필요한 자료만 선택하고 token/byte/record budget을 적용한다.
- 원본 문서/Chunk/Artifact는 영구 저장소의 ID, version, location 및 checksum으로 참조한다. Workspace에 적재한 사본은 임시 materialization이며 원본 권위를 갖지 않는다.
- Agent 간 handoff, 중간 계획, 문제점, 임시 evidence, reasoning trace 및 tool output은 ES에만 기록한다. PG에는 task identity/status/lease, terminal status, compact result metadata 및 필요한 durable reference만 기록한다.
- 실행이 terminal 상태가 되면 해당 workspace의 모든 record를 삭제한다. 사용자가 응답을 ACK하지 않거나 프로세스가 crash한 경우에도 close fence, lease 및 TTL/orphan recovery로 최종 정리한다.
- 사용자가 명시적으로 보존할 최종 결과 또는 검증된 Persistent Experience만 별도 승격 정책을 거쳐 PG/영구 Artifact로 저장한다. Workspace 전체를 보존하지 않는다.

### 4. Retrieval responsibilities

- **ANN:** Local Storage의 immutable HNSW Artifact를 사용한다. Generation 및 Embedding Model fingerprint와 연결하고 생성·검증·교체를 원자적으로 관리한다.
- **BM25 and Navigation:** PostgreSQL 기반 영구 검색/탐색 경로를 사용한다. 필요한 검색 결과와 문서 조각만 실행 Workspace에 적재한다.
- **Elasticsearch:** 영구 Knowledge 검색 DB가 아니라, 실행에 필요한 자료를 임시로 모아 Agent/LLM이 반복 검색·연결·재사용하는 working set이다. Workspace 범위 밖의 검색은 금지한다.
- Retrieval 결과는 원본 문서/Chunk 식별자와 버전·위치·hash 등 provenance를 통해 추적 가능해야 한다.
- Retrieval 실패를 숨긴 채 다른 저장소를 권위 저장소처럼 사용하는 fallback을 금지한다.

### 5. Data flow and lifecycle

1. PostgreSQL에서 요청, 권한, Project, Execution/Task identity 및 durable state를 생성/조회한다.
2. 새 execution-scoped Elasticsearch Workspace를 생성하고 metadata/lease를 설정한다.
3. PostgreSQL Navigation/Knowledge metadata와 Local HNSW/원본 Artifact에서 필요한 자료를 찾는다.
4. 선택된 문서, Chunk, retrieval candidates, evidence material 및 관련 context를 해당 Workspace에 적재한다.
5. Agent와 LLM이 동일 Workspace를 검색하며 계획·추론·협업·tool 실행·검증을 반복한다. 단계별 산출물은 ES에 기록하고 PG에는 durable control state만 갱신한다.
6. 완료 시 검증된 최종 응답/결과 metadata와 영구적으로 필요한 reference만 PG에 반영한다.
7. execution close fence를 적용하고 active admission/lease가 종료된 뒤 Workspace의 모든 record를 삭제한다.
8. 실패·취소·연결 단절·프로세스 crash로 cleanup하지 못한 Workspace는 PostgreSQL의 durable execution/recovery 상태와 ES TTL/orphan sweep으로 안전하게 회수한다.
9. HNSW Artifact 교체는 새 Artifact 검증 후 참조를 전환한다. 기존 실행이 참조 중인 Artifact를 조기 삭제하지 않는다.

Elasticsearch는 고정된 shared index set을 사용하고 record를 `workspace_id`로 격리한다. 요청마다 physical index를 생성하지 않는다. Cleanup은 해당 workspace의 record만 대상으로 하며, 전체 index나 다른 실행의 데이터를 삭제하지 않는다.

### 6. PostgreSQL and Outbox invariants

- 모든 영구 도메인의 실제 read/write 경로는 PostgreSQL을 사용한다. 설정값만 PostgreSQL이어서는 안 되며 repository, transaction, migration, handler 및 worker까지 전환한다.
- 운영 도메인 경로에서 SQLite fallback, shadow write, dual authority 및 암묵적 자동 전환을 금지한다. PostgreSQL 연결 실패는 명시적인 오류/health 상태로 드러내야 한다.
- Outbox event와 도메인 변경은 동일 PostgreSQL transaction에서 원자적으로 커밋한다.
- Consumer는 at-least-once 전달을 전제로 idempotent하게 구현한다. Claim/lease, retry, dead-letter, checkpoint 및 recovery 상태를 일관되게 관리한다.
- Outbox 완료 표시는 downstream commit 이후에만 수행한다.
- Workspace 본문은 Outbox payload 또는 PostgreSQL durable task details에 넣지 않는다. 이벤트에는 workspace/execution ID와 필요한 compact metadata/reference만 둔다.

### 7. Change-control rules

다음 변경은 이 계약과 대조하지 않고 도입하지 않는다.

- Elasticsearch에 영구 Knowledge/Domain/Vector 인덱스 또는 alias를 새로 만드는 것
- Agent/LLM의 임시 context, 중간 추론 또는 협업 문서를 PostgreSQL에 저장하는 것
- SQLite를 fallback, 병행 저장소 또는 도메인 캐시로 되살리는 것
- BM25, Navigation 또는 영구 도메인 검색을 Elasticsearch로 이전하는 것
- Local HNSW를 Elasticsearch kNN으로 대체하는 것
- 실행 종료 후 Workspace를 무기한 보존하는 것
- Workspace cleanup을 전체 Elasticsearch index 삭제로 구현하는 것

새 기능은 **데이터 소유자, 영구성, execution/workspace identity, transaction 경계, context budget, 복구 방식, 삭제 조건 및 관측 지표**를 명시한다. 이 항목을 설명할 수 없으면 구현을 시작하지 않는다.

### 8. Completion and verification gates

설계 문서 반영만으로 코드가 준수한다고 간주하지 않는다. 최소한 다음을 확인한다.

- Agent/LLM/Tool/Reviewer/Tester의 모든 reasoning 경로가 execution-scoped Workspace를 사용하며 임시 본문을 PG에 쓰지 않는지
- Workspace isolation, parent/child execution, handoff, bounded context 및 provenance
- 성공·실패·취소·disconnect·crash 후 cleanup과 orphan recovery
- PostgreSQL schema/migrations 및 모든 영구 도메인의 실제 저장/조회 경로
- 운영 코드 전체의 SQLite connection, repository, fallback, migration residue 및 dual-write 경로
- Elasticsearch index/template/alias 생성 코드에서 영구 domain/vector index가 생성되지 않는지
- HNSW Artifact fingerprint, atomic publish, concurrent reader 및 cleanup 안전성
- Outbox transaction atomicity, duplicate delivery, retry, crash recovery 및 cross-domain consistency
- Cutover 전후 checksum/count/referential integrity 및 rollback 절차
- Build, unit/integration tests, CI 결과. 실행하지 않은 검증은 **미검증**으로 표시한다.

**현재 상태 주의:** 이 계약은 목표 아키텍처다. README에 기록되었다는 사실만으로 코드가 이를 준수한다고 간주하지 않는다. 실제 구현 상태와 검증 결과는 별도로 측정한다.

현재 `master`의 PostgreSQL 전환과 universal Workspace 적용은 아직 완료되지 않았다. 확인된 SQLite fallback, 선택적 PostgreSQL startup, 도메인별 routing flag 및 잔존 worker 경로는 [PostgreSQL Storage Cutover Audit](docs/architecture/storage-cutover-audit.md)에 기록한다. 이 감사 문서는 소스 확인 결과이며 Build/Test/CI 성공이나 실제 데이터 이전을 의미하지 않는다.

---

## 개발 환경 준비

CRAI는 Windows 개발 환경을 지원합니다. 아래 버전과 경로는 예시이며 특정 개발자의 워크스테이션 구성을 의미하지 않습니다.

- Windows 10/11 x64
- Rust stable toolchain
- Node.js 및 npm
- Blender (Asset Agent 기능을 사용하는 경우)
- llama.cpp 및 호환되는 로컬 모델 (로컬 추론 Runtime을 사용하는 경우)

로컬 경로, 모델 파일, Runtime 데이터 및 Agent 인증 정보는 저장소에 Commit하지 마세요. 각 환경에 맞게 환경 변수와 로컬 설정 파일을 구성하세요.

```powershell
$PSVersionTable.PSVersion
rustc --version
cargo --version
node --version
npm --version
$env:CRAI_HOME
$env:CRAI_MODEL
$env:CRAI_HOST
$env:CRAI_PORT
```

## Elasticsearch 로컬 설치 (Windows)

CRAI Cognitive Workspace는 Elasticsearch HTTP API를 사용합니다. Windows x64 개발 PC에서는 저장소의 PowerShell 설치 스크립트로 공식 Elastic 배포판을 설치할 수 있습니다. 기본 버전은 Elasticsearch `9.6.0`이며, 설치 경로는 `%LOCALAPPDATA%\CRAI\Elasticsearch`입니다.

**설치 및 환경 변수 등록:**

```powershell
Set-Location <CRAI-repository>
.\scripts\Install-CraiElasticsearch.ps1
```

설치 후 새 PowerShell 창을 열고 Elasticsearch를 실행합니다. 실행 프로세스는 현재 터미널에서 foreground로 유지되며 `Ctrl+C`로 정상 종료할 수 있습니다.

```powershell
.\scripts\Install-CraiElasticsearch.ps1 -Action Start
```

다른 PowerShell 창에서 상태를 확인합니다.

```powershell
.\scripts\Install-CraiElasticsearch.ps1 -Action Status
Invoke-RestMethod http://127.0.0.1:9200
```

설치 스크립트는 CRAI 사용자 환경 변수도 등록합니다.

- `CRAI_ELASTICSEARCH_URL=http://127.0.0.1:9200`
- `CRAI_ELASTICSEARCH_REQUIRED=true`
- `CRAI_ELASTICSEARCH_INDEX_PREFIX=crai-workspace-v1`
- `CRAI_COGNITIVE_WORKSPACE_TTL_SECS=21600`

새 터미널에서 Backend를 재시작하면 설정이 적용됩니다. Backend 초기화 시 Workspace index가 자동으로 생성됩니다. **Architecture Constitution 기준으로 모든 Agent/LLM 추론 실행에는 Elasticsearch Workspace가 필수**입니다. `CRAI_ELASTICSEARCH_REQUIRED=false` 또는 URL 미설정으로 실행되는 degraded/legacy mode는 전환 중 호환 동작일 뿐 아키텍처 준수 상태가 아닙니다. Elasticsearch 없이 실행하면 Workspace를 요구하는 추론 작업을 성공 처리하거나 임시 context를 PostgreSQL/SQLite에 저장해서는 안 됩니다.

**로컬 개발 전용 보안 설정:** 이 스크립트는 HTTP 보안을 비활성화하는 대신 Elasticsearch HTTP/Transport 인터페이스를 `127.0.0.1`에만 바인딩합니다. 외부 네트워크에 노출하거나 운영 환경에서 사용하지 마세요. 기존 `elasticsearch.yml`이 있으면 덮어쓰지 않으며, 데이터는 설치 디렉터리와 분리된 `%LOCALAPPDATA%\CRAI\Elasticsearch\data`에 보존됩니다. 설치 파일을 다시 받으려면 `-ForceDownload`를 지정할 수 있으며 기존 설치는 timestamp backup으로 보존됩니다.

버전을 지정하려면 예를 들어 다음과 같이 실행합니다.

```powershell
.\scripts\Install-CraiElasticsearch.ps1 -Version 9.6.0
```

공식 설치 방식과 Windows ZIP 패키지 안내: [Elastic Windows ZIP 설치 문서](https://www.elastic.co/docs/deploy-manage/deploy/self-managed/install-elasticsearch-with-zip-on-windows).

## CI 정책

일반적인 `master` Push와 Merge Request는 GitLab CI Pipeline을 생성해야 합니다. 일반 개발 Push에는 `[skip ci]`를 사용하지 마세요. 검증 실패의 근본 원인을 수정하고 Pipeline 결과를 기다리세요. Push로 Pipeline이 생성되었다는 사실만으로 성공이 입증되는 것은 아닙니다. 모든 Job이 성공적으로 완료되어야 합니다.

## Qwen4-35B-A3B 모델 전환

기본 Generation 모델은 `Qwen4-35B-A3B Q4_K_M`이다. GGUF는 3개 shard로 구성되며 Router에는 첫 번째 shard 경로를 전달한다.

```powershell
.\\scripts\\Install-CraiQwen4.ps1
```

설치 스크립트는 공식 `ggml-org/Qwen4-35B-A3B-GGUF` 저장소에서 세 shard를 내려받고, Qwen4 아키텍처가 포함된 최신 안정판 Windows Vulkan llama.cpp를 기존 Runtime 디렉터리의 백업을 보존하며 교체한다. 설치 후 Qwen4 smoke test와 CRAI Runtime 전환을 수행하기 전까지 기존 Qwen3.6 모델은 삭제하지 않는다. 구형 llama.cpp `0.9.0-dev build 12144`는 Qwen4 지원 빌드로 간주하지 않는다.

## 로컬 Runtime 구성

현재까지 확인된 로컬 경로입니다.

- Repository: `D:\SaveProject\AI\CRAI`
- Runtime Home: `D:\RYOMA-AI`
- llama.cpp 실행 파일: `D:\RYOMA-AI\bin\llama.cpp`
- Model: `%CRAI_HOME%\Models\Qwen4-35B-A3B\Qwen4-35B-A3B-Q4_K_M-00001-of-00003.gguf`
- Embedding Model: `D:\RYOMA-AI\Models\Qwen3-Embedding-0.6B\Qwen3-Embedding-0.6B-Q8_0.gguf`
- Runtime Log 및 PID 파일: `D:\RYOMA-AI\runtime`
- Asset Agent 인증 정보: `%LOCALAPPDATA%\CRAI\asset-agent.json`

워크스테이션 Launcher 설정에서 확인된 로컬 서비스 Endpoint입니다.

| Service | 로컬 Endpoint | 용도 |
|---|---|---|
| Generation Runtime | `http://127.0.0.1:8081` | llama.cpp를 통한 Qwen4-35B-A3B (현재 워크스테이션 선택 모델) |
| Embedding Runtime | `http://127.0.0.1:8082` | Qwen3-Embedding-0.6B |
| Independent Reviewer Runtime | `http://127.0.0.1:8083` | 별도 llama.cpp Reviewer 모델 |
| Independent Tester Runtime | `http://127.0.0.1:8084` | 별도 llama.cpp Tester 모델 |
| Backend | `http://127.0.0.1:8080` | CRAI API |
| Frontend Dev Server | `http://127.0.0.1:5173` | Vite 개발 UI |

### Retrieval 및 독립 검증 Runtime 설정

Chat Hybrid Retrieval은 별도 설정이 없으면 활성화됩니다. 기존 배포 환경과의 호환성을 위해 아래 두 환경 변수를 지원하며, Chat 전용 변수가 우선합니다.

- `CRAI_CHAT_HYBRID_RETRIEVAL_ENABLED`: Chat Hybrid Retrieval의 명시적 설정
- `CRAI_HYBRID_RETRIEVAL_ENABLED`: 이전 설정 이름과의 호환 Alias
- 두 값이 모두 없으면 Hybrid Retrieval을 활성화합니다.
- `CRAI_KNOWLEDGE_ANN_ENABLED`는 ANN Artifact 사용 여부만 제어하며, 기본값은 비활성화입니다. 유효한 Generation/Model fingerprint가 있는 ANN Artifact를 준비한 뒤 활성화하세요.

#### Elasticsearch Dense Vector Index (Deprecated / Prohibited)

The former generation-scoped Elasticsearch dense-vector index and kNN retrieval design is **retired** and must not be reintroduced. The authoritative retrieval contract is defined in [Architecture Constitution](#architecture-constitution-authoritative): ANN uses immutable local HNSW artifacts; BM25 and Navigation use PostgreSQL; Elasticsearch is restricted to execution-scoped retrieval workspaces.

Legacy index inspection and cleanup are separate operator-controlled maintenance operations. Do not run purge operations as part of routine startup, build, sync, migration, or retrieval. Preserve workspace data and unrelated indices. A legacy index's existence is not evidence that the retired retrieval path is still supported.

`POST /api/evaluation/ann/elasticsearch/status` or legacy build endpoints, if still present for compatibility/diagnostics, must not be interpreted as an approved production retrieval path. Any remaining endpoint or provider implementation is technical debt to remove or explicitly quarantine in code.
#### ANN Artifact Build 안전 정책

- `POST /api/evaluation/ann/build`와 `POST /api/evaluation/ann/build-incremental`은 Backend 프로세스 안에서 동시에 실행되지 않습니다. 이미 Build가 진행 중이면 두 번째 요청은 Conflict로 거절됩니다.
- Build 전 Active Generation의 Chunk ID 집합과 Embedding ID 집합을 비교합니다. 하나라도 다르면 Artifact를 생성하지 않습니다.
- Incremental Build는 기존 Artifact의 Chunk ID 순서가 현재 Embedding JSONL의 정확한 Prefix인지 확인합니다. 단순한 Vector Count 비교만으로 Incremental Build를 수행하지 않습니다. Prefix가 다르면 전체 Build로 안전하게 Fallback합니다.
- HNSW Build의 raw vector payload 하한은 기본 8 GiB로 제한됩니다. Graph와 allocator overhead는 이 값에 포함되지 않으므로 실제 Peak Memory는 더 클 수 있습니다.
- 호스트의 RAM/Pagefile을 확인한 뒤에만 `CRAI_MAX_HNSW_BUILD_VECTOR_BYTES`를 조정하세요. 값은 Byte 단위이며, `0`은 제한을 명시적으로 해제합니다. 제한을 높이는 것은 메모리 안전을 보장하지 않습니다.
- 현재 Build는 원본 Embedding JSONL을 수정하지 않고 별도 immutable Artifact를 생성합니다. Build 완료 및 Artifact 검증 전까지 기본 Retrieval 경로는 변경되지 않습니다.

- `CRAI_REASONING_RUNTIME_URL`이 Primary와 다른 Runtime Origin을 가리킬 때만 Korean Query Translation을 실행합니다. 전용 Runtime이 없으면 Primary 추론 부하를 늘리지 않고 번역 Fallback을 건너뜁니다. 필요하면 `CRAI_REASONING_MODEL`로 해당 Runtime의 Model ID를 지정하세요.

Backend 시작 로그의 `CRAI Retrieval configuration`과 각 Retrieval Run의 `retrieval_configuration`, `channel_metrics`, `fallback_reasons`를 함께 확인하세요. `retrieval_channel_hits=0`만으로 PostgreSQL 저장소 장애를 판정하지 마세요. 실제 채널 실행 여부와 Fallback 사유를 먼저 확인해야 합니다. 운영 도메인 경로에 SQLite Writer가 남아 있다면 Architecture Constitution 위반으로 조사하세요.

Reviewer와 Tester는 단순히 서로 다른 Port를 설정하는 것만으로 독립성이 확보되지 않습니다. 각 Runtime이 실제로 응답하고, Primary 및 서로 간의 Model ID와 Model File SHA-256이 모두 구분되어야 합니다. 독립 모델 파일이 준비되지 않은 상태에서는 검증을 성공으로 표시하지 않고 unavailable 상태로 유지합니다. 현재 워크스테이션에서 8083/8084가 응답하지 않는다면 Reviewer/Tester 검증은 아직 구성되지 않은 것입니다.

Qwen4-35B-A3B는 현재 12 GiB급 GPU에 전체 가중치를 상주시킬 수 있는 크기가 아닙니다. `--cpu-moe`를 제거하거나 GPU Layer 값을 무조건 높이는 변경은 VRAM OOM 및 Runtime 시작 실패를 유발할 수 있으므로, GPU/CPU Offload 구성은 실제 Runtime 로그와 측정 결과를 확보한 뒤 조정하세요.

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

확인된 값은 `CRAI_HOME=D:\RYOMA-AI`, `CRAI_HOST=127.0.0.1`, `CRAI_PORT=8081`입니다. `CRAI_MODEL`은 위에 표시된 Qwen4-35B-A3B GGUF 파일을 가리켜야 합니다.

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

CRAI_HOME은 Runtime Binary, GGUF Model, Configuration, Log 및 Application Data를 위해 `D:\RYOMA-AI`에 유지합니다. 대량 문서와 검색용 Knowledge Library만 SSD의 `C:\RYOMA-AI\Knowledge`로 분리합니다. Backend가 읽는 Service Environment Variable은 다음과 같습니다.

- `CRAI_KNOWLEDGE_DIR`: Knowledge 저장소 Root. `Sources`, `Catalog`, `Chunks`, `Generations` 등을 포함합니다.
- `CRAI_KNOWLEDGE_SOURCE_DIR`: 문서 Source Directory. 기본값은 `<CRAI_KNOWLEDGE_DIR>\Sources`입니다.

Knowledge 데이터는 원본 HDD에 보존한 채 SSD로 복사하고, 파일 수/총 크기를 검증한 뒤 Backend 경로와 Navigation Catalog를 전환합니다. Repository를 Pull한 뒤 관리자 권한 PowerShell에서 실행하세요.

```powershell
Set-Location D:\SaveProject\AI\CRAI
.\scripts\Move-CraiKnowledgeToSsd.ps1
```

Script는 Root를 검증하고 Backend NSSM Environment를 변경하기 전에 Sources Tree에 파일이 있는지 확인합니다. Root, Sources, Catalog 경로를 명시적으로 설정하므로 오래된 Catalog Override가 Scanner 출력을 다른 Drive로 돌리는 일을 방지합니다. 다른 NSSM Environment 항목은 보존합니다. Migration Script는 원본 HDD 데이터를 삭제하지 않으며, 복사 검증이 성공한 뒤에만 Backend 경로를 전환합니다. `-RestartBackend`를 지정한 경우에만 CRAI-Backend를 재시작합니다.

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

- **General:** Assembly, Cpp, Engineering, General, Network, Rust, Security, SystemSoftware, Windows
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


## 추가 Knowledge 수집 계획: Assembly, Reverse Engineering 및 CRAI Intelligence

> 목적: 현재 Knowledge Base를 단순 문서 검색용으로 끝내지 않고, CRAI가 **소스 코드 → 컴파일러 IR → 기계어 → 실행 상태 → OS/하드웨어 동작**을 연결해 분석하고, 근거를 추적하며 문제를 해결할 수 있도록 확장한다.
>
> 이 절은 **수집 후보 및 우선순위 계획**이다. 아래 자료가 이미 다운로드·인덱싱되었다는 뜻은 아니다. Source를 실제로 수집한 뒤 Inventory, Extraction, Chunking, Embedding, Retrieval Evaluation까지 완료해야 수집 완료로 표시한다.

### A. Assembly Language 및 Computer Architecture: 최우선

Assembly는 x86-64만 모으는 것으로 끝내지 않는다. CRAI의 Windows 시스템 분석과 향후 ARM64/RISC-V 코드 분석을 위해 ISA, ABI, calling convention, object format, compiler output, debugging information을 함께 수집한다.

| 우선순위 | 주제 | 수집 대상 및 공식 자료 | 권장 Source 경로 |
|---|---|---|---|
| P0 | x86 / x86-64 ISA | [Intel 64 and IA-32 Software Developer Manuals](https://www.intel.com/content/www/us/en/developer/articles/technical/intel-sdm.html): instruction reference, register, flags, privilege, paging, exceptions, interrupts, VMX, PMU, optimization manuals | `Sources/Assembly/x86/Intel-SDM` |
| P0 | AMD64 ISA | [AMD64 Architecture Programmer's Manuals](https://www.amd.com/en/search/documentation/hub.html): instruction semantics, system programming, memory model, virtualization, optimization, AMD-specific extensions | `Sources/Assembly/x86/AMD64-APM` |
| P0 | x86-64 ABI | [Microsoft x64 calling convention](https://learn.microsoft.com/en-us/cpp/build/x64-calling-convention): register usage, parameter passing, stack alignment, unwind conventions | `Sources/Assembly/ABI/x86_64-SystemV-ABI` |
| P0 | Windows x64 ABI | [Microsoft x64 Calling Convention](https://learn.microsoft.com/en-us/cpp/build/x64-calling-convention) 및 [x64 exception handling](https://learn.microsoft.com/en-us/cpp/build/exception-handling-x64): shadow space, volatile/nonvolatile registers, prologue/epilogue, unwind metadata | `Sources/Assembly/ABI/Windows-x64-ABI` |
| P0 | ARM / AArch64 | [Arm Architecture Reference Manual](https://support.arm.com/documentation/): AArch64/AArch32, A64 instruction set, exception levels, system registers, memory model, NEON/SVE 관련 문서 | `Sources/Assembly/ARM/Arm-Architecture-Reference` |
| P1 | RISC-V | [RISC-V Ratified Specifications](https://docs.riscv.org/reference/isa/unpriv/unpriv-index.html) 및 [ISA Manual source](https://github.com/riscv/riscv-isa-manual): RV32/RV64, extensions, privileged architecture, calling convention 연계 | `Sources/Assembly/RISCV/RISC-V-ISA` |
| P2 | 기타 ISA | MIPS, Power ISA, SPARC, Motorola 68000 계열의 공식 Architecture/Programmer's Manual. 실제 분석 대상이 생기면 해당 버전을 선택 | `Sources/Assembly/Other-ISA` |
| P1 | Assembly 도구 | [NASM Documentation](https://www.nasm.us/docs.php), [GNU Assembler (GAS)](https://sourceware.org/binutils/docs/as/), [LLVM Integrated Assembler](https://llvm.org/docs/CommandGuide/llvm-mc.html) | `Sources/Assembly/Assemblers` |
| P1 | CPU Microarchitecture | Intel/AMD optimization manuals, Agner Fog의 공개 최적화 자료, cache hierarchy, branch prediction, OoO execution, SIMD/vectorization, memory ordering | `Sources/Assembly/Microarchitecture` |

**반드시 연결해서 학습할 개념**

- Instruction encoding/decoding, opcode, prefix, ModR/M, SIB, displacement, immediate, instruction length.
- General-purpose registers, SIMD/FPU registers, flags, control/debug registers, privilege rings 및 exception levels.
- Stack frame, calling convention, function prologue/epilogue, tail call, register spilling, stack unwinding.
- Endianness, alignment, atomic operations, cache coherence, memory ordering, fences 및 memory barriers.
- Virtual address translation, page tables, TLB, segmentation(legacy), protection, interrupt/exception handling.
- SIMD: SSE, AVX/AVX2, AVX-512, ARM NEON/SVE 등 실제 CPU 지원 여부에 따른 ISA 확장.
- Compiler optimization이 source construct를 assembly로 바꾸는 방식: inlining, devirtualization, loop transformation, vectorization, LTO, PGO.
- Debug/Release 차이, optimization으로 인한 variable elimination, instruction reordering, frame pointer omission, stripped binary의 한계.

### B. Reverse Engineering 및 Binary Analysis: 최우선

목표는 악성코드 실행이나 무단 접근이 아니라, **정당한 권한이 있는 바이너리·고객 환경·자체 빌드 산출물의 구조와 동작을 분석**하는 것이다. 분석은 격리된 VM/Sandbox에서 수행하고, 원본 파일과 분석 산출물의 Hash 및 출처를 보존한다.

| 우선순위 | 주제 | 수집 대상 및 공식 자료 | 권장 Source 경로 |
|---|---|---|---|
| P0 | Ghidra | [NSA Ghidra](https://github.com/NationalSecurityAgency/ghidra): disassembly, decompiler, processor language specification, P-code, Function/CFG, data type, scripting, extension API | `Sources/Assembly/Reverse-Engineering/Ghidra` |
| P0 | Executable formats | [Microsoft PE/COFF Format](https://learn.microsoft.com/en-us/windows/win32/debug/pe-format), PDB and Windows loader references | `Sources/Assembly/Binary-Formats` |
| P0 | Debug symbols | [DWARF Standard](https://dwarfstd.org/), [Microsoft PDB / DIA SDK](https://learn.microsoft.com/en-us/visualstudio/debugger/debug-interface-access/debug-interface-access-sdk), CodeView 및 unwind metadata | `Sources/Assembly/Debug-Information` |
| P0 | Binary analysis framework | [angr Documentation](https://docs.angr.io/en/latest/): loader, CFG recovery, symbolic execution, backward slicing, decompiler, data dependency | `Sources/Assembly/Reverse-Engineering/angr` |
| P1 | Disassembly library | [Capstone](https://www.capstone-engine.org/): multi-architecture disassembly API, instruction detail, operand/register access | `Sources/Assembly/Reverse-Engineering/Capstone` |
| P1 | Binary lifting / IR | [Ghidra P-code](https://github.com/NationalSecurityAgency/ghidra), [LLVM IR](https://llvm.org/docs/LangRef.html), [QEMU TCG](https://www.qemu.org/docs/master/devel/index-tcg.html), VEX IR documentation | `Sources/Assembly/Binary-IR` |
| P1 | Dynamic instrumentation | [Frida](https://frida.re/docs/), [DynamoRIO](https://dynamorio.org/), [Intel Pin](https://www.intel.com/content/www/us/en/developer/articles/tool/pin-a-dynamic-binary-instrumentation-tool.html): runtime tracing, API interception, instruction instrumentation | `Sources/Assembly/Dynamic-Analysis` |
| P1 | Debugging | [GDB Documentation](https://sourceware.org/gdb/documentation/), [WinDbg documentation](https://learn.microsoft.com/en-us/windows-hardware/drivers/debugger/), LLDB documentation | `Sources/Assembly/Debuggers` |
| P1 | Emulation | [QEMU Documentation](https://www.qemu.org/docs/master/): user/system emulation, TCG, CPU translation, execution record/replay | `Sources/Assembly/Emulation/QEMU` |
| P2 | Symbolic execution | [angr](https://docs.angr.io/), [Triton](https://triton-library.github.io/), [Z3](https://microsoft.github.io/z3guide/): path constraints, SMT solving, symbolic memory and taint | `Sources/Assembly/Symbolic-Execution` |
| P2 | Binary comparison | BinDiff documentation, Diaphora documentation, function/basic-block matching, semantic diff, patch diff | `Sources/Assembly/Binary-Diff` |

**Reverse Engineering 문서에서 반드시 확보할 지식**

- PE/COFF: DOS Header, NT Headers, Sections, RVA/VA/File Offset, Imports/Exports, Relocations, TLS, Resources, Load Config, Exception Directory, Authenticode, ASLR/DEP/CFG.
- Mach-O: Header, Load Commands, Segments/Sections, dyld, Code Signature, Universal/Fat Binary.
- Debug metadata: PDB, CodeView, DWARF, source-line mapping, inline call site, stack unwind, symbol server.
- Static analysis: disassembly, function boundary recovery, CFG, call graph, cross-reference, type recovery, decompilation, data-flow, alias analysis, program slicing.
- Dynamic analysis: debugger, breakpoints, watchpoints, API/system-call tracing, memory/register snapshots, instruction trace, deterministic replay.
- Compiler fingerprints: optimization level, compiler/runtime signatures, RTTI, vtables, exception handling, C++ name mangling, Rust symbol mangling, generic/monomorphized code.
- Security analysis: stack/heap corruption, integer overflow, use-after-free, race condition, unsafe deserialization, cryptographic misuse, mitigation detection.
- Windows driver analysis: PE images, kernel symbols, IOCTL interfaces, calling context, privilege boundary.

### C. Compiler, Linker, Runtime 및 Intermediate Representation

CRAI가 C++/Rust 소스와 바이너리 사이를 오가며 분석하려면 Assembly 지식만으로는 부족하다. Compiler IR, optimization pass, linker, loader, runtime 및 ABI를 하나의 연결된 지식 영역으로 구성한다.

| 우선순위 | Source | 수집 범위 | 권장 경로 |
|---|---|---|---|
| P0 | [LLVM Project Documentation](https://llvm.org/docs/) | LLVM IR, LangRef, pass pipeline, alias analysis, MemorySSA, code generator, MC layer, ORC JIT | `Sources/Engineering/Compilers/LLVM` |
| P0 | [Rust Compiler Development Guide](https://rustc-dev-guide.rust-lang.org/) | rustc query system, HIR/MIR, borrow checking, trait solving, monomorphization, codegen, incremental compilation | `Sources/Rust/Rust-Compiler-Dev-Guide` |
| P0 | [GCC Internals](https://gcc.gnu.org/onlinedocs/gccint/) | GIMPLE, RTL, optimization passes, register allocation, target backend | `Sources/Engineering/Compilers/GCC` |
| P1 | [Linkers and Loaders](https://www.iecc.com/linker/) 및 LLVM lld documentation | Static/Dynamic Linking, relocation, symbol resolution, loader, LTO, linker scripts | `Sources/Engineering/Linkers-Loaders` |
| P1 | [Compiler Explorer](https://godbolt.org/) | Source/Compiler/Optimization/Target별 assembly 비교를 위한 재현 예제 및 사용 문서 | `Sources/Assembly/Compiler-Explorer` |
| P1 | ABI 및 C++ ABI | Itanium C++ ABI, Microsoft C++ ABI 관련 공개 문서, name mangling, RTTI, vtable, exception ABI | `Sources/Cpp/ABI` |

### D. OS Internals, Kernel, Driver 및 Hardware Interface

CRAI는 Windows 운영체제 장애와 시스템 코드를 중심으로 분석한다.

| 우선순위 | Source | 수집 범위 | 권장 경로 |
|---|---|---|---|
| P0 | [Windows Driver Documentation](https://learn.microsoft.com/en-us/windows-hardware/drivers/) | WDM, KMDF, UMDF, IRP, I/O Manager, Object Manager, Memory Manager, synchronization, IRQL, Driver Verifier | `Sources/Windows/Driver-Internals` |
| P0 | [Windows Internals / Sysinternals](https://learn.microsoft.com/en-us/sysinternals/) | Process/Thread, Handle, Token, Virtual Memory, Object, Registry, ETW, Debugging. 공개 공식 문서와 도구 사용 문서 중심 | `Sources/Windows/Internals-Advanced` |
| P1 | CPU architecture manuals | MMU, cache, TLB, interrupt controller, IOMMU, PCIe, DMA, memory ordering | `Sources/SystemSoftware/Hardware-Interfaces` |

### E. Program Analysis, Static Analysis 및 Formal Methods

이 영역은 CRAI의 Project Engineering, Data Flow, Control Flow, Taint, Program Slicing, Deadlock Detection, Verification 품질을 직접 끌어올리는 핵심 지식이다.

| 우선순위 | Source | 수집 범위 | 권장 경로 |
|---|---|---|---|
| P0 | [Clang Static Analyzer](https://clang.llvm.org/docs/ClangStaticAnalyzer.html) | path-sensitive symbolic execution, checker, bug report, interprocedural analysis | `Sources/Engineering/Program-Analysis/Clang-SA` |
| P0 | [LLVM Alias Analysis](https://llvm.org/docs/AliasAnalysis.html), [MemorySSA](https://llvm.org/docs/MemorySSA.html) | points-to, alias, memory def/use, clobber, Mod/Ref | `Sources/Engineering/Program-Analysis/LLVM-Analysis` |
| P0 | [CodeQL Documentation](https://codeql.github.com/docs/) | data-flow, taint tracking, path query, source/sink/sanitizer, query libraries | `Sources/Security/CodeQL` |
| P1 | [SVF](https://github.com/SVF-tools/SVF) | value-flow graph, pointer analysis, interprocedural analysis, memory SSA | `Sources/Engineering/Program-Analysis/SVF` |
| P1 | [Z3 Guide](https://microsoft.github.io/z3guide/) | SMT, bit-vector, array, arithmetic, constraints, solver integration | `Sources/Engineering/Formal-Methods/Z3` |
| P1 | [CBMC](https://www.cprover.org/cbmc/) | bounded model checking, assertions, pointer safety, concurrency checks | `Sources/Engineering/Formal-Methods/CBMC` |
| P1 | [TLA+](https://lamport.azurewebsites.net/tla/tla.html) | state machine, invariants, liveness, distributed protocol verification | `Sources/Engineering/Formal-Methods/TLAplus` |
| P1 | [Alloy Documentation](https://alloytools.org/documentation.html) | relational modeling, constraints, architecture/protocol model checking | `Sources/Engineering/Formal-Methods/Alloy` |
| P2 | [Rust MIR documentation](https://rustc-dev-guide.rust-lang.org/mir/index.html) 및 Miri | borrow/lifetime 관련 MIR, undefined behavior 탐지, interpreter 기반 검증 | `Sources/Rust/Compiler-Analysis` |

### F. Concurrency, Distributed Systems 및 Database Internals

DAG Scheduler, Worker Lease, Retry/Recovery, Idempotency, Multi-Agent arbitration 및 persistent memory의 정확성을 높이기 위한 수집 영역이다.

- [Tokio Documentation](https://tokio.rs/tokio/tutorial), [Tokio API](https://docs.rs/tokio/latest/tokio/): async scheduler, task cancellation, synchronization, channels, runtime.
- [Rust Atomics and Locks](https://marabos.nl/atomics/): atomic ordering, lock-free primitives, memory model.
- [PostgreSQL Documentation](https://www.postgresql.org/docs/): MVCC, transaction isolation, WAL, indexes, query planner, recovery.
- [SQLite Documentation](https://www.sqlite.org/docs.html): WAL, locking, transactions, B-tree, query planner, crash recovery.
- [etcd Documentation](https://etcd.io/docs/): Raft, lease, watch, consistency, distributed coordination.
- [Temporal Documentation](https://docs.temporal.io/): durable execution, workflow replay, retries, activity semantics.
- [FoundationDB Documentation](https://apple.github.io/foundationdb/): transaction model, distributed storage concepts.
- [Jepsen Analyses](https://jepsen.io/analyses): distributed system consistency and failure case studies. 각 사례의 시스템 버전과 테스트 조건을 함께 저장한다.

권장 경로: `Sources/Engineering/Concurrency`, `Sources/Engineering/Distributed-Systems`, `Sources/Engineering/Databases`.

### G. Networking, Identity 및 Security Engineering

현재 CRAI의 Windows/AD/Entra 및 시스템 운영 분석 역량을 높이는 자료다. Protocol specification과 vendor 운영 문서를 구분해서 저장한다.

- [RFC Editor](https://www.rfc-editor.org/): TCP, UDP, DNS, TLS, HTTP, Kerberos, LDAP, OAuth 2.0, OpenID Connect 및 관련 RFC.
- [Microsoft Learn: Active Directory Domain Services](https://learn.microsoft.com/en-us/windows-server/identity/ad-ds/): AD DS architecture, replication, Kerberos, LDAP, DNS, Group Policy.
- [Microsoft Learn: Microsoft Entra ID](https://learn.microsoft.com/en-us/entra/identity/): identity, app registration, service principal, managed identity, workload identity.
- [MITRE ATT&CK](https://attack.mitre.org/): technique/tactic taxonomy, detection strategy, data source. 공격 절차는 방어 분석과 탐지 맥락으로만 인덱싱한다.
- [MITRE CWE](https://cwe.mitre.org/), [NIST NVD](https://nvd.nist.gov/): weakness taxonomy, vulnerability metadata, CVE/CVSS.
- [OWASP Cheat Sheet Series](https://cheatsheetseries.owasp.org/): secure implementation patterns.
- [OpenTelemetry Documentation](https://opentelemetry.io/docs/): trace, metric, log, context propagation.

권장 경로: `Sources/Network/Protocols-RFC`, `Sources/Windows/Active-Directory-Advanced`, `Sources/Security/Identity`, `Sources/Security/Vulnerability-Research`, `Sources/Engineering/Observability`.

### H. AI/LLM Runtime, Retrieval 및 Knowledge Engineering

CRAI 자체 지능의 병목을 줄이기 위해 모델 추론, retrieval, 평가, memory 및 agent 시스템의 원리와 실전 운영 자료를 확보한다.

- [llama.cpp Documentation](https://github.com/ggml-org/llama.cpp/tree/master): GGUF, quantization, KV cache, context, batching, speculative decoding, server API, GPU backend.
- [Hugging Face Transformers Documentation](https://huggingface.co/docs/transformers/): model architecture, tokenizer, generation, cache, quantization.
- [vLLM Documentation](https://docs.vllm.ai/): continuous batching, PagedAttention, KV cache management, scheduling, serving.
- [NVIDIA CUDA Programming Guide](https://docs.nvidia.com/cuda/cuda-c-programming-guide/): memory hierarchy, streams, events, occupancy, kernel execution.
- [NVIDIA Nsight Systems](https://docs.nvidia.com/nsight-systems/), [Nsight Compute](https://docs.nvidia.com/nsight-compute/): GPU/CPU timeline, kernel profiling, bottleneck analysis.
- [FAISS Documentation](https://faiss.ai/): vector index, ANN, recall/latency/memory trade-offs.
- [Qdrant Documentation](https://qdrant.tech/documentation/): vector search, filtering, hybrid retrieval, payload index.
- [BEIR Benchmark](https://github.com/beir-cellar/beir), [MTEB](https://github.com/embeddings-benchmark/mteb): retrieval/embedding benchmark dataset and evaluation methodology.
- [RAGAS Documentation](https://docs.ragas.io/): RAG evaluation dimensions and metrics.
- [DSPy Documentation](https://dspy.ai/): declarative LM pipelines and optimization.
- [OpenTelemetry](https://opentelemetry.io/docs/): model/runtime/retrieval tracing and latency attribution.

권장 경로: `Sources/AI/Inference-Runtime`, `Sources/AI/RAG-Retrieval`, `Sources/AI/Evaluation`, `Sources/AI/Agent-Systems`, `Sources/AI/GPU-Optimization`.

### I. 추가 수집 우선순위 및 실행 순서

| 단계 | 수집 묶음 | 이유 | 완료 조건 |
|---|---|---|---|
| 1 | x86/x64 Assembly + Windows x64 ABI + PE/COFF + PDB + Ghidra | Windows 바이너리/장애 분석과 C++/Rust 시스템 분석에 즉시 활용 | 공식 문서와 Ghidra source 확보, format/ABI/ISA 핵심 문서 Extraction 성공 |
| 2 | Windows PE/COFF + PDB + WinDbg + Windows kernel internals | Windows binary, symbol, syscall, kernel 분석 연결 | PE/Debug info/ABI를 하나의 분석 주제로 cross-retrieval 가능 |
| 3 | LLVM IR + rustc MIR + GCC + linker/loader | Source → IR → Assembly → Binary 설명 연결 | C++/Rust 예제의 단계별 compiler output을 평가 데이터로 확보 |
| 4 | Clang Static Analyzer + CodeQL + SVF + Z3/CBMC | CRAI Program Analysis와 Taint/Slicing/Verification 강화 | 동일한 취약 예제에서 CFG/Data Flow/Taint 결과 비교 |
| 5 | ARM64 + RISC-V + QEMU + Capstone + angr | Multi-architecture reverse engineering 확장 | 동일한 분석 질문을 x86-64와 ARM64/RISC-V 자료에서 평가 |
| 6 | Concurrency + Database + Distributed Systems + TLA+ | DAG recovery, lease, deadlock, replay, idempotency 강화 | failure scenario와 invariant 기반 테스트 데이터 확보 |
| 7 | LLM Runtime + GPU + Retrieval Evaluation + Agent Systems | CRAI의 실제 모델/검색/에이전트 성능 개선 | latency, recall, answer faithfulness, memory provenance 평가 데이터 확보 |

**먼저 수집할 최소 P0 묶음:** Intel SDM, AMD64 APM, Windows x64 ABI, Arm ARM, PE/COFF, PDB, DWARF 5, Ghidra, LLVM LangRef, rustc-dev-guide, Clang Static Analyzer, CodeQL, Windows Driver Documentation.

### J. 수집·인덱싱 품질 규칙

1. **공식 문서 우선:** ISA/ABI/Executable Format/OS API는 vendor 또는 표준화 기구 원문을 기준으로 한다. 블로그와 튜토리얼은 해설 자료로 별도 분류한다.
2. **버전 고정:** 문서마다 upstream URL, Git commit/tag 또는 release/version, retrieval date, license, SHA-256을 기록한다. `latest` 문서는 수집 시점의 commit/version을 별도로 보존한다.
3. **중복 제거:** 같은 문서의 HTML/PDF/Markdown mirror를 무조건 중복 인덱싱하지 않는다. 원본/정식 버전을 canonical source로 지정하고 다른 형식은 대체 포맷으로 연결한다.
4. **Binary 분리:** PDF/HTML/Markdown/Source code는 Extractor 지원 여부를 확인한다. EXE, DLL, object, firmware, disk image, model, archive는 일반 텍스트 Extractor에 넣지 않는다. Binary 분석 결과는 별도 Artifact 및 Provenance를 가진 파생 문서로 관리한다.
5. **실행 금지:** 수집된 바이너리나 샘플을 Sync/Extraction 과정에서 실행하지 않는다. Dynamic Analysis는 승인된 실습 샘플과 격리 환경에서 별도 수행한다.
6. **라이선스 준수:** 공식 공개 문서, 오픈소스 Repository, 명시적으로 재배포 가능한 자료를 우선한다. 유료 도서/강의, NDA 자료, 무단 미러, 라이선스 불명확한 데이터는 수집/재배포하지 않는다.
7. **Evidence 보존:** 문서 Chunk에는 Source URI, Version/Commit, Heading/Page, Offset, Content Hash를 연결한다. Reverse Engineering 파생 결과에는 Binary SHA-256, Tool/Version, Analysis Configuration, Address Range, Confidence를 추가한다.
8. **Confidence 구분:** 표준 명세의 사실, 도구의 heuristic 추정, 분석자가 작성한 해석을 서로 다른 Evidence Type으로 저장한다. Decompiler의 C 유사 코드를 원본 Source로 간주하지 않는다.
9. **Cross-domain Retrieval:** "C++ virtual call → vtable → ABI → machine instructions → PE relocation → runtime loader"처럼 개념 간 관계를 검증하는 질문을 Evaluation Dataset에 추가한다.
10. **Incremental Sync:** 기존 Active Generation을 유지한 채 신규/변경 문서만 처리한다. Sync 후 검색 평가와 Provenance 검증을 통과해야 Knowledge 추가 완료로 기록한다.

### K. CRAI Intelligence를 위한 핵심 평가 질문

수집한 문서가 실제 지능 향상에 기여하는지 아래와 같은 질문으로 확인한다.

- C++/Rust 함수 하나가 x86-64에서 어떤 calling convention과 register allocation으로 변환되었는가? 근거가 되는 ABI/ISA/Compiler 문서는 무엇인가?
- Windows PE에서 동적 심볼과 import resolution은 어떤 근거로 분석하는가?
- Stripped binary에서 function boundary와 call graph를 어떤 근거로 추정했으며 confidence는 얼마인가?
- Decompiler 결과와 원본 assembly가 불일치할 때 어떤 정보를 우선해야 하는가?
- 특정 memory write의 source부터 sink까지 interprocedural path와 alias를 추적할 수 있는가?
- Lock acquisition order의 cycle이 실제 deadlock 가능성을 의미하는지, 어떤 runtime evidence가 필요한가?
- Worker가 중간에 종료된 경우 lease, idempotency key, checkpoint 및 event ledger를 이용해 안전하게 복구할 수 있는가?
- Retrieval 결과의 답변 근거가 원본 문서의 정확한 section/page/version까지 추적되는가?
- 같은 질문을 x86-64, ARM64, RISC-V 대상으로 했을 때 ISA별 차이를 구분하면서 공통 개념을 유지하는가?
- LLM이 확실하지 않은 분석을 사실처럼 단정하지 않고, Evidence 부족/도구 추정/검증 완료를 구분하는가?

**최종 목표:** CRAI가 단순히 Assembly 문법이나 API 문서를 찾아주는 수준을 넘어서, 소스 코드·컴파일러·ABI·기계어·OS·Runtime의 연결 관계를 설명하고, 분석 결과를 재현 가능한 Evidence와 함께 제시하도록 만드는 것이다.

## CRAI Knowledge 수집 및 Incremental Sync

현재 로컬 Inventory에서 Engineering, Blender Manual, glTF, Bevy v0.20.1, MPFB2, Blender Python API, Rustc-Dev-Guide 및 Tokio 자료가 확인되었습니다. 이미 수집된 Engineering/Bevy 다운로드 스크립트는 제거했으며, 기존 로컬 Source Tree와 Manifest는 삭제하지 않았습니다.

- 누락된 LLVM-IR, Capstone, angr, Ghidra, Rust-Atomics-and-Locks 자료가 필요할 때만 \`scripts/Download-CRAIIntelligenceKnowledge.ps1\`를 실행합니다.
- 누락된 MPFB binary asset packs가 필요할 때만 \`scripts/Download-AssetKnowledge.ps1\`를 실행합니다.
- 이미 수집된 Blender Manual, Bevy, MPFB2, Blender Python API는 다른 경로에 다시 Clone/Download하지 않습니다.
- 기존 Source를 색인할 때는 \`scripts/Sync-CRAIKnowledge.ps1\`를 별도로 실행합니다. 이 스크립트는 Embedding preflight와 Backend \`POST /api/knowledge/sync\`만 수행하며 Source 다운로드/Clone/삭제를 하지 않습니다.

Sync는 Incremental 방식이며 FullRebuild를 호출하지 않습니다. 파일 Inventory는 파일 존재를 증명할 뿐 Extraction, Chunking, Embedding 또는 Retrieval 완료를 증명하지 않습니다.

## Knowledge source workflow (2026-12-04 inventory)

The local file inventory confirms that Engineering, Blender Manual, glTF and Bevy v0.20.1 collections already exist. Their one-time download scripts have been removed to prevent rerunning completed collection jobs. The existing source trees and manifests are not deleted.

- Run `scripts/Download-CRAIIntelligenceKnowledge.ps1` only when the missing LLVM-IR, Capstone, angr, Ghidra or Rust-Atomics-and-Locks references are needed. Existing Rustc-Dev-Guide and Tokio sources are reused under `Sources\Rust`.
- Run `scripts/Download-AssetKnowledge.ps1` only when the missing MPFB binary asset packs are needed. It does not clone Blender Manual or Bevy and reuses the existing MPFB2 and Blender Python API files.
- Run `scripts/Sync-CRAIKnowledge.ps1` separately to perform Embedding preflight and incremental Knowledge Sync over the existing local source tree. It does not download, clone, update or delete source repositories.

Routine Sync never invokes FullRebuild and never removes local Knowledge, Generation or Checkpoint data. File presence in the inventory is not proof of extraction, chunking, embedding or retrieval completion.
