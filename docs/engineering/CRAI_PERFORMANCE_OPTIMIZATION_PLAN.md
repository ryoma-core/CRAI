# CRAI 전체 성능 최적화 계획 및 미검증 작업 기록

- 작성일: 2026-12-08
- 기준 브랜치: `master`
- 기준 HEAD: `34aaba977e97cd9893b05a597d2fb7c0bcce9909`
- 범위: Backend Rust, Asset Agent Rust, Frontend TypeScript/React, PowerShell 도구, Native llama.cpp patch/telemetry
- 작업 정책: 성능 개선이 실제 CPU/메모리/IO 비용을 낮추거나 처리량·지연시간을 개선한다는 근거가 있어야 채택한다. 비트 단위 최적화 자체를 목표로 삼지 않는다.
- **중요 상태: 코드 수정은 시작했으나 이번 최적화 변경은 테스트와 빌드를 아직 실행하지 않았다. 성능 향상 수치도 아직 측정하지 않았다.**

## 1. 현재 조사 범위와 기준

GitLab master 저장소 트리에서 확인한 파일 수:

- 전체 파일: 322
- Rust: 93
- TypeScript/TSX: 13
- Python: 17
- PowerShell: 62

이는 저장소 트리의 파일 수이며 실행 중 CPU profile이나 성능 기준값은 아니다. 현재는 소스 정적 탐색을 통한 1차 후보 식별 단계다.

이번 작업 전 Windows 검증은 별도 인계 문서 `2026-12-08_HANDOFF.md`에 기록된 7 PASS / 0 FAIL이다. 이 결과는 최적화 코드가 포함되기 전의 검증이며, 아래 변경의 유효성 증거로 재사용하지 않는다.

## 2. 성능 최적화 원칙

1. **CPU 회귀 금지:** 더 적은 메모리 할당을 위해 더 많은 CPU 연산을 하거나, 분기·복사 제거를 위해 과도한 변환을 추가하는 식의 상쇄 최적화는 피한다.
2. **측정 우선:** 기준값 없이 추측만으로 hot path를 재작성하지 않는다. CPU time, wall time, throughput, p50/p95 latency, peak RSS, allocation/IO volume을 함께 비교한다.
3. **알고리즘 우선:** 불필요한 중첩 탐색, 반복적인 HashMap 조회, 매 요청 재계산, 전체 정렬 등을 먼저 검토한다. 미세한 instruction-level 튜닝은 그 이후다.
4. **의미 보존:** 검색 순위, tie-break, ACL, evidence provenance, checkpoint, retry/idempotency, lease fencing, crash recovery 결과를 바꾸지 않는다.
5. **안전한 Rust:** 성능 근거 없이 unsafe, 수동 메모리 관리, SIMD, 복잡한 lock-free 구조를 도입하지 않는다.
6. **메모리와 CPU 동시 평가:** allocation 감소가 복사 비용이나 재계산 비용 증가로 상쇄되지 않는지 확인한다.
7. **Bounded resource:** 캐시와 batch 크기는 무제한으로 키우지 않는다. CPU/RAM/VRAM 압력 시 기존 admission/backpressure 정책을 우선한다.
8. **단계별 변경:** 한 번에 한 hot path 또는 한 계층을 변경하고, 변경 전후를 별도 benchmark로 비교한다.

## 3. 전체 최적화 워크스트림

### P0. Baseline 및 측정 체계

목표: 최적화가 실제로 빨라졌는지, CPU 사용량을 증가시키지 않았는지 판단할 수 있는 기준을 만든다.

- BM25 query corpus별 latency, candidate 수, query term 수 기록
- HNSW build/search latency, ef/search parameter, vector count, peak memory 기록
- Retrieval 전체 단계별 BM25/ANN/fusion/rerank 시간 분리
- Knowledge Sync의 scan/extract/chunk/embed/index/activation 시간과 처리량 기록
- Workspace Scanner의 파일 수, bytes, parse 시간, hash 시간, skipped/error 수 기록
- Runtime admission queue wait, lease duration, provider request latency를 분리
- Agent/DAG의 queue wait, dispatch, DB transaction, retry 횟수 기록
- Frontend의 route chunk 크기, render commit, 큰 리스트 DOM 수 기록
- 측정 데이터에 OS, CPU, RAM, GPU, model/provider, dataset fingerprint, build profile 기록

Acceptance:
- 동일 입력과 동일 설정으로 baseline을 반복 측정할 수 있어야 한다.
- CPU time과 wall time을 함께 기록한다.
- 최적화 전후의 기능 결과와 검색 품질이 동일한지 확인한다.

### P1. Retrieval / Search hot path

우선순위가 가장 높은 CPU 후보 영역이다.

- BM25: query별 IDF/document-frequency/rare-term 통계를 query당 한 번 계산한다.
- BM25: 후보 문서별 query-term posting 탐색 비용을 profile로 측정하고, 필요할 때 posting-driven accumulator 또는 top-k selection을 검토한다.
- Tokenizer: ASCII/Unicode/Hangul 처리의 allocation과 반복 scan을 측정한다. 현재 분해 규칙과 언어별 토큰 결과는 보존한다.
- Disk BM25: SQLite statement 재사용, transaction/batch 크기, query plan, lock hold time을 측정한다.
- ANN/HNSW: vector clone, 정렬, index load/build, candidate mapping 비용을 분리 측정한다.
- Retriever: BM25/ANN 결과의 중복 제거, ID mapping, fusion 단계에서 불필요한 String/Vec 복사를 줄인다.
- Knowledge Search: URL canonicalization, tokenization, 후보 정렬 및 snippet 제한 비용을 측정한다.
- Cache는 model ID, generation ID, source fingerprint 등 정확한 invalidation key를 갖는 경우에만 적용한다.

Acceptance:
- 검색 결과 ID와 순위, 점수 의미, evidence/source 연결이 baseline과 일치해야 한다.
- 동일 corpus/query에서 CPU time 또는 p95 latency가 개선되어야 한다.
- 캐시 hit율이 낮거나 invalidation 비용이 이득보다 크면 적용하지 않는다.

### P2. Knowledge Pipeline 및 Embedding

- Chunk content 전체 clone을 피할 수 있는 borrow/reference 기반 batch 구성 검토
- Embedding request payload 생성과 JSON serialization의 중복 여부 확인
- Batch 크기와 bounded queue/backpressure가 CPU/RAM/endpoint 처리량에 미치는 영향 측정
- 변경되지 않은 문서·chunk·embedding 재사용 경로의 hash 및 manifest lookup 비용 측정
- Checkpoint flush 빈도와 durability 비용의 균형 측정
- Generation staging 및 activation의 filesystem/SQLite IO를 단계별 측정
- shard merge 시 불필요한 전체 materialization과 반복 정렬 검토
- 기존 Active Generation 보호 및 crash recovery 의미는 절대 약화하지 않는다.

Acceptance:
- Incremental Sync의 unchanged source가 불필요하게 재추출/재임베딩되지 않아야 한다.
- 완료된 checkpoint의 재실행이 멱등적이어야 한다.
- 신규 Generation 검증 전 Active Generation을 교체하지 않아야 한다.

### P3. Workspace Intelligence / Project Engineering

- Directory traversal의 중복 metadata/stat 호출 확인
- 파일 확장자·크기·ignore 판정을 가능한 한 앞단에서 수행
- Hashing과 parsing의 불필요한 재읽기 제거 여부 측정
- Parser/tree-sitter 인스턴스 재사용 가능성 및 thread-safety 확인
- Symbol/Dependency graph 구축에서 중복 String allocation과 반복 lookup 검토
- 대규모 dependency graph의 cycle/path 탐색 복잡도 측정
- 대용량 파일, 깊은 디렉터리, 심볼 수 증가에 대한 bounded memory 확인

Acceptance:
- Scan 결과, symbol identity, dependency edge, skipped/error 분류가 동일해야 한다.
- 깊은 트리와 대형 workspace에서 stack growth 및 memory peak가 제한되어야 한다.

### P4. Runtime Manager / Async / DAG / Multi-Agent

- Runtime admission의 polling interval 및 queue wakeup 비용 검토. busy-wait 또는 과도한 25ms polling이 있는 경로는 실제 wait 분포를 측정하고 notification 기반 대안을 검토한다.
- SQLite distributed lease의 query count, transaction 길이, lock contention 측정
- Async task가 CPU-heavy parse/index 작업을 executor를 막는 방식으로 실행하는지 확인
- Bounded channel, semaphore, backpressure 및 cancellation 전파 검토
- lock을 잡은 상태로 await하지 않는지 검사
- DAG dispatch/recovery의 lease epoch, CAS, retry backoff 및 idempotency 비용과 안전성 확인
- Multi-Agent message payload serialization과 event persistence의 중복 처리 확인
- 실패 시 side effect 재실행을 방지하는 경계를 유지한다.

Acceptance:
- 동시 요청 증가 시 queue wait, throughput, CPU saturation을 측정한다.
- lease owner가 중복으로 유효해지지 않아야 한다.
- cancellation/timeout/recovery 후 job/run 상태가 일관되어야 한다.

### P5. Database / Persistence / Archive

- SQLite EXPLAIN QUERY PLAN 및 실제 인덱스 사용 확인
- N+1 query, 반복 prepare, 작은 transaction 과다 여부 확인
- 불필요한 JSON encode/decode와 row materialization 제거
- WAL checkpoint, busy timeout, connection pool wait 및 transaction duration 측정
- Cold Archive 압축 레벨과 CPU/공간/복원 latency 균형 측정
- 대용량 event/history 조회의 pagination과 bounded result 확인

Acceptance:
- DB migration 호환성, crash durability, transaction atomicity가 유지되어야 한다.
- 인덱스 추가는 write amplification 및 저장공간 비용을 함께 평가한다.

### P6. Asset Agent / Windows Sandbox / Asset Production

- Agent request/response JSON parse 및 serialization 중복 제거
- Blender/process spawn 및 stdout/stderr pipe 처리의 병목 측정
- Job Object quota 설정 비용과 실제 worker 제한 동작 확인
- GLB validator의 반복 buffer scan 및 allocation 검토
- Content-addressed store의 hashing, copy, atomic publication 비용 측정
- Python asset scripts의 subprocess/파일 IO 중복 확인

Acceptance:
- CPU/RAM/active process 제한과 fail-closed 정책을 유지한다.
- GLB 검증 결과 및 digest identity가 바뀌지 않아야 한다.
- 임시 파일/부분 파일이 최종 경로에 노출되지 않아야 한다.

### P7. Frontend React / TypeScript

- 큰 `App.tsx`의 책임 분리와 workspace lazy loading 검토
- 실제 React Profiler 근거가 있는 컴포넌트만 memo/useMemo/useCallback 적용
- 불필요한 전체 state 변경 및 큰 object 재생성 범위 축소
- 대량 메시지/프로젝트/검색 결과 리스트 virtualization 검토
- 동일 API 데이터의 중복 fetch 및 불필요한 JSON 변환 확인
- CSS 중복/과도한 selector 및 asset bundle 크기 점검
- code splitting은 초기 load 개선과 route 전환 비용을 함께 비교한다.

Acceptance:
- 기존 화면/기능/상태 전환이 유지되어야 한다.
- React Profiler에서 실제 render 수/commit duration이 개선되어야 한다.
- memoization으로 CPU 비용이 증가하거나 dependency 관리가 복잡해지면 적용하지 않는다.

### P8. Native llama.cpp / Runtime Telemetry

- 기존 patch series는 Windows checkout 적용, compile, CUDA build 및 runtime counter cross-check가 완료되기 전까지 검증 완료로 취급하지 않는다.
- telemetry snapshot lock/serialization 비용을 측정하고 sampling frequency를 조절한다.
- KV/MoE counters의 정확성과 실제 allocator/runtime state 일치 여부를 확인한다.
- inference critical path에 동기식 telemetry IO나 과도한 lock을 넣지 않는다.
- telemetry를 위해 inference throughput이 떨어지지 않는지 비교한다.

Acceptance:
- patch 적용/컴파일 성공, counter cross-check, inference throughput 및 latency 회귀 없음.
- 측정할 수 없는 값은 추정치로 대체하지 않고 unavailable로 남긴다.

### P9. Security / Reliability Regression Guard

모든 최적화는 다음 불변조건을 유지해야 한다.

- Authentication, authorization, project ACL, Agent role/capability allowlist
- Path traversal 및 untrusted file boundary
- Credential/secret 보호 및 로그 redaction
- Lease epoch/fencing, CAS, idempotency
- Knowledge Generation/Checkpoint/Active pointer atomicity
- Evidence provenance, claim relation scope 및 confidence 의미
- Windows Job Object/AppContainer fail-closed behavior
- Cancellation, timeout, bounded retries, crash recovery

## 4. 이번 첫 번째 코드 최적화 변경

파일: `backend/src/bm25.rs`

변경:
- 후보 문서 × query term scoring 루프 안에서 반복하던 document frequency 조회와 IDF 계산을 query별 사전 계산으로 이동했다.
- rare-term 여부와 explicit-identifier 여부도 query-term metadata에 함께 보관한다.
- 후보 문서별 scoring에서는 posting lookup과 문서별 TF/length 계산을 수행한다.
- 검색 점수 공식, rare-term threshold, query repetition weight, coverage/identifier/phrase bonus, 후보 순서 및 최종 정렬은 유지하도록 변경했다.

기대 효과:
- IDF 및 document-frequency 계산의 반복 횟수를 후보 문서 수에 비례해 반복하지 않고 query term 수 기준으로 제한한다.
- CPU 절감 가능성이 있는 알고리즘 수준의 변경이다. 실제 CPU time/latency 향상은 benchmark 전까지 미확정이다.

변경 커밋:
- `14e1cfb4`: BM25 query statistics 사전 계산 변경
- `34aaba97`: 동일 파일의 함수/impl 경계 정리

**검증 상태: NOT RUN**
- Backend fmt: 미실행
- Backend unit tests: 미실행
- Backend check/clippy: 미실행
- Backend release build: 미실행
- Retrieval golden/benchmark: 미실행
- 전체 Windows 7-item validation: 미실행

위 변경은 source edit만 완료한 상태이며, 컴파일 가능성·정확성·성능을 아직 확인하지 않았다. 다음 작업은 반드시 포맷/테스트/빌드 및 검색 regression 확인부터 수행한다. 실패 시 수정하거나 되돌린 뒤 benchmark를 진행한다.

## 5. 다음 실행 순서

1. 현재 master에서 `backend/src/bm25.rs` 변경 diff 검토.
2. Backend formatting, BM25 unit tests, 전체 Backend tests, check, release build 실행.
3. Retrieval golden/regression을 실행하고 기존 결과와 비교.
4. 동일 dataset/query set으로 BM25 baseline과 변경 버전 CPU time, p50/p95, candidate count 측정.
5. 효과가 확인되면 다음 P1 후보(Posting traversal 및 Retriever fusion)를 하나씩 최적화.
6. 그 다음 P2 Knowledge Pipeline, P3 Workspace Scanner, P4 Runtime/DAG, P5 DB, P6 Asset Agent, P7 Frontend, P8 Native runtime 순서로 확장.
7. 각 단계마다 변경/테스트/빌드/benchmark 상태를 따로 기록한다.

## 6. 금지 사항

- 측정 없이 전체 코드에 일괄적인 `Arc`, `Cow`, SIMD, unsafe, lock-free 구조를 적용하지 않는다.
- CPU 사용량 증가를 RAM 절감 또는 코드 라인 감소로 정당화하지 않는다.
- 기존 검색 의미와 결과를 임의로 바꾸지 않는다.
- 전체 저장소를 한 번에 대규모 리팩터링하지 않는다.
- 테스트/빌드를 실행하지 않은 변경을 완료/검증으로 표시하지 않는다.
- 최적화 작업 중 KB Sync, CRAI 서비스 실행, OCI 배포를 시작하지 않는다.

## 7. 작업 상태 요약

- [x] 저장소 구성 및 주요 성능 후보 1차 인벤토리
- [x] BM25 query-wide statistics 사전 계산 코드 수정
- [x] 최적화 계획 및 검증 보류 상태 기록
- [ ] BM25 변경 diff 검토 및 formatting
- [ ] Backend tests / check / release build
- [ ] Retrieval regression 및 golden evaluation
- [ ] CPU/latency benchmark
- [ ] 나머지 hot path별 단계적 최적화

다음 세션에서는 이 문서의 미완료 항목부터 진행한다. 현재 작업 상태는 **코드 변경은 작성했으나 테스트와 빌드는 미진행**이다.


## 8. 2026-12-09 안전한 1차 BM25 최적화 진행 기록

기준 변경 전 코드: `34aaba977e97cd9893b05a597d2fb7c0bcce9909`
현재 코드 변경 커밋:
- `9dc00d41`: BM25 scoring loop의 invariant 계산을 loop 밖으로 이동
- `84d97879`: Query/Unicode tokenizer의 불필요한 연산 축소

이번에 적용한 단순 최적화:

1. **문서 길이 정규화 이동**
   - 기존에는 후보 문서의 document length 및 length ratio를 매칭된 Query Term마다 계산했다.
   - 이를 후보 문서당 한 번 계산하도록 이동했다.
   - 검색 점수 공식은 동일하다.

2. **Query repetition weight 사전 계산**
   - Query Term의 반복 가중치는 문서별로 달라지지 않는다.
   - Query Term metadata 생성 시 한 번 계산하고 모든 후보 문서에서 재사용한다.

3. **Explicit identifier 집합 제거**
   - 기존에는 Query Term을 복제해 별도 HashSet을 만들었다.
   - 동일한 판정 함수를 사용해 identifier 개수를 계산하고, Query Term metadata에 bool을 저장하도록 변경했다.
   - 별도 HashSet 및 String clone을 제거했다.

4. **Unicode token 최소 길이 검사 단축**
   - Unicode buffer는 Hangul/CJK 문자만 포함한다.
   - 전체 scalar count 대신 최대 두 scalar만 확인해 최소 두 글자 여부를 판정한다.
   - tokenizer의 토큰 생성 규칙은 유지한다.

예상 이점은 후보 문서별 반복 산술 연산 감소, query-term String clone/HashSet allocation 제거, Unicode token 전체 길이 scan 감소다. 실제 CPU 감소율은 측정하지 않았으며 아직 성능 개선을 확정하지 않는다.

### 복잡도가 높아 이번에 보류한 항목과 이유

- **BM25 posting-driven accumulator / top-k selection:** 후보 문서 × Query Term binary search를 posting 기반 누적 방식으로 바꾸면 큰 개선 가능성이 있지만, 점수 누적 순서, 동점 정렬, 부동소수점 합산 순서 및 검색 결과 일치성을 검증해야 한다. Golden test와 benchmark 전에는 변경하지 않는다.
- **HNSW vector clone / ownership 변경:** index build/load/search의 소유권과 lifetime 경계를 바꿀 수 있다. 큰 메모리 이득 가능성은 있지만 코드 영향 범위가 넓고 동시성·수명 검증이 필요하다.
- **Workspace Scanner 병렬화:** 파일 I/O와 CPU parser의 병목 비율을 모르는 상태에서 병렬화하면 디스크 경합, CPU saturation, 메모리 peak가 증가할 수 있다. Profile 및 bounded concurrency 설계 전까지 보류한다.
- **Runtime polling → notification 전환:** polling을 줄일 가능성은 있지만 timeout, cancellation, lost wakeup, fairness 및 distributed lease renewal 동작을 함께 검증해야 한다. 단순 치환하지 않는다.
- **Agent Execution JSON/clone 대규모 정리:** 17k 라인 규모의 코드에서 데이터 소유권과 side effect 경계가 얽혀 있다. 호출 경로와 lifetime을 추적하지 않은 대량 변경은 피한다.
- **Disk BM25 SQLite schema/query 변경:** 인덱스 및 transaction 변경은 write amplification, migration, lock contention을 유발할 수 있어 실제 EXPLAIN/benchmark 결과 전까지 보류한다.

### 이번 세션 검증 상태

- Source edits: 완료
- GitLab commit: 완료
- Formatting: 미실행
- Unit tests: 미실행
- Backend check: 미실행
- Release build: 미실행
- Retrieval golden/regression: 미실행
- CPU/latency benchmark: 미실행

**현재 상태는 코드 변경만 반영된 상태다. 테스트와 빌드를 진행했다고 표시하지 않는다.**


## 9. 2026-12-09 KB Retrieval 및 Agent 호출 경로 분석

기준 HEAD: `1cf490a0f5b25512ee0947b89f55b42d6a3ae079`

### 9.1 Disk BM25 Query Term 통계 조회 최적화

분석 대상: `backend/src/disk_bm25.rs::DiskBm25Index::search`

호출 흐름:
1. Query tokenize 및 stopword 제거, term frequency 집계
2. Query phrase 및 identifier/rare-term metadata 계산
3. SQLite query connection 획득
4. 각 query term의 document frequency 조회
5. IDF 계산 및 scoring용 VALUES relation 구성
6. SQLite가 Posting join, BM25 scoring, 정렬 및 LIMIT 수행
7. SearchResult 반환 → Retriever의 BM25/ANN fusion → 최종 Chunk lazy load

기존 반복 비용:
- Query term마다 `SELECT document_frequency FROM term_stats WHERE term=?1`를 별도로 실행했다.
- Query term이 N개이면 scoring SQL 전에 최대 N개의 SQLite statement가 실행됐다.
- 해당 조회와 SQL 문자열/파라미터 준비가 connection MutexGuard를 보유한 구간 안에 있어 다른 검색 요청의 connection 대기 시간을 늘릴 가능성이 있었다.

적용 변경:
- Query term의 순서를 한 번 수집해 통계 조회와 scoring VALUES relation에서 동일하게 사용한다.
- ordinal이 포함된 CTE와 LEFT JOIN으로 모든 term의 document frequency를 한 번의 SQLite statement에서 조회한다.
- 누락된 통계는 기존 동작과 동일하게 0으로 취급한다.
- IDF는 기존과 동일한 Rust 수식으로 계산한다. BM25 점수 SQL, rare-term threshold, identifier/coverage/phrase bonus, 정렬 및 LIMIT은 변경하지 않았다.
- term entry 수집과 통계 SQL 문자열 구성은 connection 획득 전에 수행해 lock hold 구간에서 불필요한 할당/문자열 조립을 제외했다.

기대 효과:
- 통계 조회 statement 수를 Query Term 수에 비례하는 N회에서 1회로 줄인다.
- connection lock을 보유한 상태의 SQLite 왕복 및 준비 비용을 줄인다.
- 실제 CPU/latency 개선 수치는 benchmark 전까지 미확정이다.

변경 커밋:
- `6085a66f`: Query Term 통계 조회를 단일 SQLite statement로 batch 처리
- `1cf490a0`: 통계 조회용 term ordering/SQL 준비를 connection lock 획득 전으로 이동

### 9.2 Retriever 후속 경로에서 확인한 후보

분석 대상: `backend/src/retriever.rs::search_hybrid_queries_impl`

- Planned query별 BM25 검색 실행
- Primary/Secondary ANN 후보를 수신
- 각 ANN 후보마다 `DiskBm25Index::contains_chunk_id`를 호출해 active generation ID인지 검증
- query별 RRF, planned query 간 RRF 수행
- 최종 후보마다 `load_chunk`로 SQLite byte offset 조회 후 원본 JSONL을 열고 seek/read/deserialize

후속 최적화 후보:
- ANN 후보별 단건 `contains_chunk_id` 호출을 query/batch 단위 membership 검증으로 합칠 수 있는지 검토한다.
- 단, stale ANN ID가 RRF 순위를 밀어내지 않도록 fusion 전에 유효성 검증을 유지해야 한다.
- `load_chunk`의 파일 open/seek/deserialize는 최종 반환 수와 함께 측정하고, batch load가 실제로 이득인지 확인한다.
- 현재 이 두 항목은 코드 변경하지 않았다.

### 9.3 Agent Execution에서 확인한 후보

분석 대상:
- `run_tool_followup_inner`
- `build_project_experience_context`
- `refresh_project_experience_consolidation`
- `enrich_experience_groups_with_embeddings`
- `build_agent_role_state_context`
- `build_agent_message_bus_context`
- `verify_inter_agent_evidence_refs`

확인한 반복 비용 후보:
- `build_project_experience_context`는 호출 때마다 consolidation refresh를 요청한다.
- `refresh_project_experience_consolidation`은 `BEGIN IMMEDIATE` 트랜잭션 안에서 최근 최대 5,000개 experience row를 읽고 모든 필드를 SHA-256으로 digest한 뒤 기존 snapshot digest와 비교한다. 변경이 없어도 이 검증 경로는 반복된다.
- `build_agent_message_bus_context`는 최대 20개 메시지를 읽고 evidence reference를 순회한다. 파일/artifact reference마다 canonicalize, metadata 조회, open/read, SHA-256 계산을 수행하며 전체 byte/ref budget을 공유한다.
- `run_tool_followup_inner`는 request payload 전체를 clone한 뒤 message history trimming, context append, action result compaction, JSON serialization을 수행한다. Reviewer/Tester 병렬 호출에서는 각 호출이 독립 payload를 필요로 할 수 있으므로 단순히 clone을 제거하면 안 된다.
- `build_agent_role_state_context`는 run-level/task-level DB 조회와 JSON decode/문자열 직렬화를 수행한다. 결과 수는 제한되어 있어 experience refresh/evidence verification보다 우선순위가 낮을 가능성이 있다.

Agent 영역은 아직 수정하지 않았다. 특히 Experience snapshot invalidation은 데이터 변경을 놓치면 오래된 memory를 반환할 수 있고, evidence verification은 path containment, digest pinning, byte/ref budget을 보존해야 한다.

다음 단계 전에 확인할 사항:
1. `agent_experiences`의 모든 INSERT/UPDATE/DELETE 경로와 관련 schema/index를 조사한다.
2. Experience source version 또는 변경 marker를 신뢰성 있게 갱신할 수 있는지 확인한다.
3. 중복 evidence locator가 실제로 발생하는지와 동일 요청 안에서 결과를 안전하게 재사용할 수 있는지 확인한다.
4. Reviewer/Tester 병렬 실행에서 payload ownership과 request isolation을 보존한다.

### 9.4 이번 변경 검증 상태

- Source edit 및 GitLab read-back: 완료
- Backend formatting: 미실행
- Disk BM25 unit tests: 미실행
- Backend unit/integration tests: 미실행
- Backend check/release build: 미실행
- Retrieval golden/regression: 미실행
- CPU/latency/lock-wait benchmark: 미실행

**위 변경은 소스 반영만 확인했다. 컴파일, 동작 일치, 성능 향상은 아직 검증되지 않았다.**


### 9.5 Agent Evidence Reference Ownership 최적화

분석 대상: `verify_inter_agent_evidence_refs` 및 `verify_specialist_findings_evidence`

호출 경로:
- Message Bus context: DB의 `evidence_refs_json`을 `Value`로 파싱한 뒤 verifier에 소유권을 넘긴다.
- Specialist findings: finding 내부의 `evidence_refs`를 검증한 뒤 동일 finding에 검증 결과를 다시 기록한다.

기존 비용:
- verifier는 입력 `Value`의 각 reference object를 `clone()`한 다음 별도의 `Vec<Value>`에 담았다.
- Specialist findings caller도 `evidence_refs` 전체를 `cloned()`한 후 verifier 결과로 원래 필드를 덮어썼다.
- 두 caller 모두 원본 reference 배열을 이후 별도로 재사용하지 않으므로 이 복사는 불필요했다.

적용 변경:
- verifier가 전달받은 `Value`를 소유한 상태에서 배열을 제한된 reference 수만큼 truncate하고 각 항목에 verification 결과를 직접 삽입한다.
- Specialist findings caller는 `evidence_refs`를 object에서 remove해 소유권을 verifier에 넘기고, 검증 완료 후 같은 위치에 결과를 다시 삽입한다.
- 별도 reference object clone 및 결과 Vec materialization을 제거했다.
- path canonicalization, sensitive path 거부, digest 검증, file size limit, 전체 byte/ref budget, 처리 순서 및 출력 구조는 유지하도록 변경했다.

기대 효과:
- Message Bus context에서 reference 수에 비례하던 JSON Value clone 및 추가 Vec allocation을 제거한다.
- Specialist findings에서도 reference array 전체 clone을 제거한다.
- 파일 read/hash 자체는 줄이지 않는다. 동일 파일 reference 재사용은 consistency와 budget 의미를 추가 검토한 후 별도 판단한다.

변경 커밋:
- `314615e0`: Agent evidence reference in-place enrichment

검증 상태:
- Source edit 및 GitLab read-back: 확인 필요
- Formatting, unit tests, backend check/build: 미실행
- Evidence path/digest/budget regression: 미실행


### 9.6 ANN Candidate Membership Batch 검증

분석 대상: `Retriever::search_hybrid_queries_impl` → `DiskBm25Index::contains_chunk_id`

기존 경로:
- 각 planned query의 Primary ANN hit마다 SQLite membership query를 실행했다.
- Secondary ANN hit도 같은 방식으로 각각 조회했다.
- 각 후보마다 connection pool의 round-robin index 선택, Mutex lock, SQLite statement 실행이 반복됐다.
- stale ANN ID가 fusion 순위를 밀어내지 않도록 이 검증은 RRF 전에 수행되어야 한다.

적용 변경:
- 모든 planned query의 Primary/Secondary ANN candidate ID를 먼저 모으고 borrowed `&str` 기준으로 중복 제거한다.
- `DiskBm25Index::contains_chunk_ids`를 추가해 최대 500개 ID씩 SQLite `IN` query로 검증한다.
- 전체 candidate union을 검증한 결과 HashSet을 query별 filtering에서 재사용한다.
- 기존처럼 active Chunk table에 존재하지 않는 ID는 RRF 전에 제거한다.
- DB 오류/lock 오류 시 해당 ID batch는 유효 후보로 인정하지 않는 fail-closed 동작을 유지한다.
- query별 후보 순서와 ANN rank는 변경하지 않는다. HashSet은 membership 판정에만 사용한다.

기대 효과:
- 후보 수에 비례하던 SQLite query/lock 횟수를 500개 ID당 한 번으로 축소한다.
- Primary/Secondary 및 여러 planned query 사이의 중복 ID는 한 번만 검증한다.
- 실제 latency 및 lock wait 개선은 benchmark 전까지 미확정이다.

변경 커밋:
- `5f760797`: ANN candidate membership checks를 batch 처리

### 9.7 현재 변경 검증 상태

- GitLab master read-back: Disk BM25 batch term-stat lookup, ANN membership batch lookup, Agent evidence in-place enrichment 확인
- Backend formatting: 미실행
- Unit/integration tests: 미실행
- Backend check/release build: 미실행
- Retrieval golden/regression: 미실행
- Agent evidence security/budget regression: 미실행
- CPU/latency/lock-wait/allocation benchmark: 미실행

**현재는 소스 변경과 GitLab 저장 여부만 확인된 상태다. 컴파일 및 기능/성능 검증은 아직 수행하지 않았다.**


### 9.8 Embedding Pipeline Batch Content Ownership 최적화

분석 대상: `build_generation_embeddings`, `build_generation_secondary_embeddings`, `embed_batch`

호출 흐름:
- Chunk JSONL을 한 줄씩 읽고 이전 Embedding Store에 존재하지 않는 Chunk를 bounded batch에 보관한다.
- Batch flush 시 `embed_batch`가 provider 입력용 `Vec<String>`을 만들고 Embedding 요청을 수행한다.
- 반환된 vector와 Chunk ID를 `EmbeddingRecord`로 묶어 checkpoint에 먼저 저장한 다음 live store에 upsert한다.
- 성공한 batch는 caller가 즉시 `clear()`하고 실패하면 현재 Sync가 오류로 종료된다.

기존 반복 비용:
- `embed_batch`는 각 Chunk의 `content`를 `clone()`해 provider 입력용 `Vec<String>`을 만들었다.
- 요청이 진행되는 동안 원본 batch와 복제된 텍스트가 동시에 살아 있어 batch content 메모리가 중복됐다.
- 성공 후 원본 batch는 바로 clear되며, 실패 시 caller는 pipeline을 종료하므로 원본 content를 재사용하지 않는다.

적용 변경:
- `embed_batch`가 mutable batch를 받도록 변경했다.
- provider 입력 문자열은 `std::mem::take(&mut chunk.content)`로 원본 String buffer의 소유권을 이동해 구성한다.
- Chunk ID는 records/checkpoint 생성에 필요하므로 유지한다.
- Primary/Secondary embedding 경로의 모든 batch flush 호출을 mutable batch 전달로 변경했다.
- provider retry 동안 이동된 `texts`가 유지되며, retry가 종료될 때까지 동일 입력을 재사용한다.
- checkpoint 저장 후 store upsert 순서는 변경하지 않았다.

세 단계 검토:
1. **함수 내부:** content는 provider 입력 외에 사용되지 않으며 String clone이 불필요했다.
2. **호출자:** 성공하면 즉시 batch를 비우고 실패하면 pipeline이 종료되어 content를 되돌려 사용할 경로가 없다.
3. **후속 작업:** retry는 `texts`를 계속 사용하므로 입력이 보존되고, durable checkpoint 및 store upsert 순서는 그대로다.

기대 효과:
- Batch 크기에 비례하는 content String deep clone과 중복 buffer를 제거한다.
- Provider 요청 중 batch content의 중복 메모리 점유를 줄인다.
- 실제 RSS/CPU 개선은 benchmark 전까지 미확정이다.

변경 커밋:
- `6a47b0fc`: Chunk content buffer를 embedding request로 move

검증 상태:
- Source edit 및 GitLab read-back: 확인
- Formatting/unit tests/backend check/build: 미실행
- Embedding checkpoint/retry/resume regression: 미실행


### 9.9 DAG Task Unlock Impact 반복 계산 제거

분석 대상: `build_agent_task_dag` 및 `task_unlock_impact`

기존 경로:
- Topological wave 정렬의 sort comparator에서 `task_unlock_impact`를 양쪽 task에 대해 호출했다.
- 해당 함수는 매 호출마다 전체 Task 목록을 순회하고 각 후보의 `details` JSON에서 dependency 배열을 다시 파싱했다.
- Comparator는 정렬 과정에서 여러 번 호출되므로 동일한 Task의 unlock impact가 반복 계산됐다.
- 즉시 실행 가능 Task 목록을 만들 때도 각 Task마다 같은 전체 탐색을 다시 수행했다.

적용 변경:
- `task_unlock_impacts`를 추가해 Task 목록을 한 번 순회하며 pending dependent 수를 `BTreeMap`에 사전 계산한다.
- 각 dependent의 dependency 목록은 해당 계산 중 한 번 파싱하고, `BTreeSet`으로 중복 dependency를 제거한다.
- 기존 의미를 유지한다: dependent 상태는 `planned` 또는 `in_progress`, 자기 자신에 대한 dependency는 제외하며, 동일 dependent가 같은 task를 여러 번 참조해도 한 번만 센다.
- Topological wave sort와 immediate-ready 정렬은 사전 계산된 map에서 O(log N) lookup만 수행한다.
- 정렬 tie-break 및 task priority 기준은 변경하지 않았다.

세 단계 검토:
1. **함수 내부:** comparator 내부에서 전체 Task scan과 JSON dependency parsing을 반복하던 구조를 확인했다.
2. **데이터 의미:** 중복 dependency와 self-dependency를 기존 `any()` 의미와 동일하게 처리하도록 계산했다.
3. **후속 경로:** wave sort와 immediate-ready group이 동일한 사전 계산값을 사용하므로 정렬 기준이 달라지지 않는다.

기대 효과:
- sort comparator 호출 횟수에 비례하던 O(N) 전체 scan 및 JSON parse를 제거한다.
- unlock impact 계산을 전체 dependency edge 수에 비례하는 단일 pass로 제한한다.
- 실제 scheduler latency 개선은 benchmark 전까지 미확정이다.

변경 커밋:
- `5f760797` 이전 HEAD 이후 추가된 DAG optimization commit은 GitLab read-back에서 확인 후 이 항목에 기록한다.

보류:
- `claim_ready_tasks_impl`의 lease claim, dispatch insert, audit persistence는 transaction atomicity와 lease epoch fencing이 결합되어 있다. 현재는 per-task SQL/JSON 비용을 발견했지만, claim/attempt/dispatch/audit의 원자성 검증 없이 batch SQL로 합치지 않는다.
- Persistent worker의 project scan 및 stale-run recovery도 fairness/cursor/recovery ordering이 포함되어 있어 단순 polling 변경은 보류한다.
