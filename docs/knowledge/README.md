# CRAI Knowledge 영역 분리

CRAI Knowledge는 General과 Asset 두 개의 독립 영역으로 운영하는 것을 목표로 한다.

- [General Knowledge](General/README.md): 일반 엔지니어링 지식과 General LLM
- [Asset Knowledge](Asset/README.md): 3D·게임 에셋 제작 지식과 Asset LLM

각 영역은 Source, Manifest, Generation, Embedding, Vector Index, BM25 Index, Checkpoint 및 Sync Lock을 독립적으로 소유해야 한다.

## 공통 불변 조건

- 동일 영역의 Sync는 동시에 하나만 실행한다.
- 서로 다른 영역의 Sync는 서로의 상태를 수정하지 않는 범위에서 병렬 실행할 수 있다.
- 문서 ID와 Content Hash, Chunk ID, Embedding Model ID를 이용해 중복 처리를 방지한다.
- Checkpoint는 완료된 Stage와 Artifact의 정체성을 확인할 수 있어야 한다.
- Index Upsert와 Retry는 멱등적이어야 한다.
- 새 Generation의 검증과 Retriever 준비가 끝나기 전에는 Active Generation을 교체하지 않는다.
- 영역 간 삭제 판정은 절대 교차하지 않는다.
- 기존 Generation과 Checkpoint를 보존한다. 전체 Sync/Rebuild/Re-embedding은 별도 승인 없이는 실행하지 않는다.

## 구현 순서

1. Backend 설정에 General 및 Asset Knowledge Domain을 추가한다.
2. 각 Domain에 별도 Source Root와 Knowledge Root를 연결한다.
3. Sync API가 Domain을 명시적으로 선택하도록 한다.
4. Lock, Manifest, Checkpoint 및 Generation을 Domain별로 격리한다.
5. Embedding Artifact와 Vector/BM25 Index의 Domain 소유권을 검증한다.
6. Query Router가 Workspace/Agent Mode에 따라 올바른 Retriever를 선택하도록 한다.
7. 상호 삭제 방지, 중복 Sync, Crash Recovery 및 Retrieval Routing 테스트를 수행한다.

## 자원 및 장시간 실행 정책

- Knowledge Sync의 Embedding HTTP 요청에는 고정 Timeout을 적용하지 않는다.
- 연결 오류, HTTP 408, 429 및 5xx는 지수 Backoff 후 재시도한다. 영구적인 4xx는 재시도하지 않는다.
- CPU Worker 수와 Embedding Batch는 CPU/RAM/응답 처리량을 관측해 조절한다.
- Bounded Queue와 Backpressure로 메모리 사용량을 제어한다.
- 디스크 읽기는 병렬화하고 작은 쓰기는 적절히 병합하되, Checkpoint 및 Generation 게시의 내구성 보장을 약화하지 않는다.
- 자원 부족 시 작업을 지연시켜도 완료된 작업을 다시 수행하지 않도록 한다.

## 현재 구현과 목표의 차이

현재 Backend의 Sync 진입점은 단일 knowledge_source_dir() 및 knowledge_root_dir()를 사용한다. 단일 Root 기준 프로세스 간 Build Lock, 문서별 Checkpoint/Journal, Incremental Artifact 재사용은 존재하지만, General/Asset의 완전한 독립 Generation 및 Index 경로가 구현됐다고 간주해서는 안 된다.

이 문서는 설계 기준이다. 기존 D:\RYOMA-AI\Knowledge 자료를 이동하거나 새 Generation을 만들기 전에 Backend의 Domain 분리 구현과 로컬 Source 분류를 먼저 완료한다.

## Persistent Sync Jobs (Windows operator workflow)

The background Sync API stores its current job in `State/SyncJobs/current.json`
and appends lifecycle events to `State/SyncJobs/events.jsonl`. The job ID and
last recorded stage survive a backend restart. On startup, a previously running
job is marked `interrupted`; posting to the resume endpoint starts the same job
again and relies on the existing verified document and embedding checkpoints.

- `POST /api/knowledge/sync/start`: start a new Incremental Sync, or attach the
  existing resumable job when it is paused/interrupted.
- `GET /api/knowledge/sync/status`: read job ID, status, stage and error.
- `POST /api/knowledge/sync/pause`: request a cooperative pause.
- `POST /api/knowledge/sync/resume`: resume a paused/interrupted job.

Pause is currently honored at safe stage boundaries: after Extraction/Generation
build and after Embedding publication, before Retriever activation. A pause
requested during an Embedding batch does not abort that batch; it waits for the
Embedding stage to finish. A hard backend stop can interrupt the current
uncommitted batch, while already flushed Embedding checkpoint batches and
document checkpoints remain available for restart recovery. The Active
Generation pointer is not changed by a pause.

Use the PowerShell entry points:

```powershell
# Start in the background and return immediately
.\scripts\Sync-CRAIKnowledge.ps1 -NoWait

# Attach to a running job, wait for completion, or resume a paused/interrupted job
.\scripts\Sync-CRAIKnowledge.ps1

# Inspect, request a safe pause, or resume
.\scripts\Control-CRAIKnowledgeSync.ps1 -Action status
.\scripts\Control-CRAIKnowledgeSync.ps1 -Action pause
.\scripts\Control-CRAIKnowledgeSync.ps1 -Action resume
```

The legacy synchronous `POST /api/knowledge/sync` endpoint remains available
for existing evaluation and crash-injection tooling. New operator workflows
should use the persistent background job endpoints above.
