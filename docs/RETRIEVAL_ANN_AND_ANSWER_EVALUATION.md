# CRAI Retrieval ANN and Answer Evaluation Design

Status: implementation integrated on master; compilation, tests, and real-corpus validation remain pending.

This document records the safe implementation boundary for the current multi-million-vector
Knowledge generation. It does not modify, rebuild, or migrate any existing Generation,
Embedding JSONL, checkpoint, or active-generation pointer.

## 1. Current retrieval baseline

The default Knowledge `Retriever` now uses a disk-backed SQLite BM25 index and,
when a compatible embedding provider is configured, a generation-scoped HNSW artifact.
BM25 Posting lists, term document frequencies, Chunk byte offsets, and normalized phrase
content are stored in SQLite. Chunk bodies are read lazily from the original JSONL only
for selected results. The existing `VectorIndex` remains an exact-search reference in
the paired ANN evaluator and in bounded project-semantic retrieval; it is no longer the
default Knowledge vector index.

When explicitly enabled, the HNSW query path reloads the immutable artifact through `HnswIo`, retains the I/O
owner for the graph lifetime, maps point IDs through disk-backed Chunk ID/offset files,
and fuses BM25 and ANN rankings with RRF. The multi-gigabyte Embeddings JSONL is streamed
during index construction rather than materialized as a `Vec<SourceVector>`.

**Build-memory limitation:** `Hnsw::new` and incremental inserts still construct the
HNSW graph in process memory before `file_dump`. Streaming the source JSONL removes the
second full embedding-vector copy, but does not make HNSW graph construction fully
disk-backed or prove a bounded peak-RAM ceiling. Real build-memory measurement remains
mandatory.

## 2. ANN acceptance requirements

An ANN implementation must satisfy all of the following before it can become the
default retrieval backend:

1. Preserve the current exact VectorIndex as a reference implementation and fallback.
2. Build a separate, versioned ANN artifact from the active generation's existing
   embeddings. Never regenerate embeddings as part of ANN index construction.
3. Bind the artifact to the exact generation ID, embedding model ID, dimensions,
   vector count, and source embedding artifact fingerprint.
4. Reject stale, partial, malformed, or incompatible ANN artifacts and fall back
   explicitly. Never silently combine vectors from different generations or models.
5. Write to a temporary artifact, validate it, then atomically publish it. Keep the
   previous valid artifact until the replacement is fully verified.
6. Support bounded build memory, cancellation, progress reporting, and restart/resume.
7. Keep ANN parameters explicit and versioned. Do not silently change recall/latency
   behavior after a dependency or configuration update.

## 3. Candidate ANN approaches

### HNSW

HNSW is the preferred first candidate for high-recall in-memory approximate nearest
neighbor search. It supports incremental graph construction and query-time control via
search breadth. Its graph adds memory overhead, and construction over millions of
vectors can be expensive. The graph must be persisted separately from the source
Embedding JSONL and validated against the generation fingerprint.

### IVF / Product Quantization

IVF or IVF-PQ may reduce resident memory and narrow the candidate scan, but requires
centroid training and careful quantization/recall tuning. Training must use a
deterministic sample from the active generation and record its sampling seed,
training parameters, and source fingerprint. Quantization error must be measured
against exact cosine results.

### Selection rule

Do not select a backend based only on theoretical complexity or a single query.
Benchmark HNSW and any IVF-PQ candidate against exact search using the same fixed
query set and active generation. Record Recall@K, MRR, nDCG@K, p50/p95 latency,
index build duration, resident memory, and artifact size.

Initial rollout must be opt-in. Exact search remains available as a diagnostic
oracle and rollback path until the ANN recall and operational limits are accepted.

## 4. ANN validation protocol

For each query in a human-reviewed golden set:

- Run exact Vector Search and ANN with the same embedding and K.
- Compute ANN-vs-exact neighbor Recall@K independently of relevance Recall@K.
- Also run the labeled retrieval evaluation to measure actual source relevance.
- Record cold-start and warm-query latency separately.
- Include short, long, Korean, English, multi-domain, and low-frequency technical terms.
- Include empty/invalid vector, dimension mismatch, stale artifact, and missing artifact cases.

ANN neighbor Recall measures agreement with exact search. It does not prove that either
ranking is relevant to the user's question. Both metrics are required.

## 5. Retrieval evaluation versus answer evaluation

The existing `backend/src/evaluation.rs` is a retrieval evaluator. Its labels are
expected source paths; its metrics measure source retrieval and ranking. It does not
measure generated answer correctness or whether a citation actually supports a claim.

Keep two independent evaluation suites:

### Retrieval evaluation

- Input: question, expected source paths, active generation, retrieval mode.
- Metrics: source Recall@K, Precision@K, MRR, nDCG@K.
- ANN-specific metric: neighbor Recall@K against exact Vector Search.
- Output: ranked source paths and retrieval diagnostics.

### Answer and citation evaluation

A separate dataset should contain reviewed questions, reference claims or answer
criteria, required evidence sources, and claim-to-source relationships. Evaluate:

- Claim correctness: each material answer claim is supported by the reference evidence.
- Citation precision: cited sources support the claim they are attached to.
- Citation recall: material evidence-backed claims include citations when required.
- Unsupported-claim rate: material claims with no supporting evidence.
- Citation identifier validity: markers refer to sources actually injected into the prompt.
- Completeness: requested requirements are addressed, with truncation reported separately.

Citation identifier validation is a structural check only. It must not be presented as
semantic grounding. CRAI's response metadata now reports this distinction explicitly.
A future semantic evaluator may use deterministic claim matching plus human review or
an independently configured judge model, but judge-model scores must be labeled as
model-judged and must not be treated as ground truth.

Do not combine retrieval and answer metrics into one aggregate score. Report them
separately so a retrieval regression cannot be hidden by fluent generation, and a
generation regression cannot be misattributed to retrieval.

## 6. Rollout gates

ANN must not be enabled by default until exact-vs-ANN and labeled retrieval comparisons
are complete on the user's real active generation. Answer evaluation must not claim
semantic correctness until its dataset has reviewed evidence labels and its scoring
has been independently checked.

No test pass, benchmark result, ANN recall, or answer-quality score is claimed by this
design document.


## 7. Implemented evaluation endpoints

### Answer Evaluation Engine

`POST /api/evaluation/answers/run` accepts a reviewed answer dataset and per-case
response annotations. Expected claims map to required source paths. Observed claims
carry citation IDs, and the response carries the citation registry (ID to source path).
The engine reports expected-claim coverage, citation-source precision, citation-ID
validity, unsupported-claim rate, and completeness. Reports are persisted under
`Data/Evaluations/AnswerReports`.

Important limitation: observed claims must currently be supplied as structured
annotations. The engine uses deterministic token-set Jaccard similarity as a
candidate claim matcher. This is a lexical heuristic, not semantic entailment or
proof that a source supports a claim. The report explicitly marks semantic
correctness as not evaluated. Human-reviewed claim annotations remain the quality
ground truth; an independent judge model is a future optional evaluator.

### Intent-specific Top-K profile evaluation

`POST /api/evaluation/intent-top-k/run` runs the same retrieval dataset against
one or more explicit Top-K profiles. Each profile must define all five current
intent keys: `troubleshooting`, `code_engineering`, `technical_analysis`,
`knowledge_lookup`, and `general_conversation`. Every case is assigned using
the current deterministic Cognitive Core classifier, then evaluated with the
profile's value for that intent using Planned Hybrid retrieval. The report
includes the dataset fingerprint, generation ID, per-case intent and selected
Top-K, and aggregate retrieval metrics. This makes candidate profiles comparable
without changing production policy values.

Example request profile:

```json
{
  "dataset": {
    "version": "golden-v1",
    "cases": [
      {
        "id": "case-1",
        "question": "Windows service error diagnosis",
        "expected_sources": ["Windows/Services/troubleshooting.md"]
      }
    ]
  },
  "profiles": [
    {
      "name": "current",
      "values": {
        "troubleshooting": 32,
        "code_engineering": 28,
        "technical_analysis": 24,
        "knowledge_lookup": 16,
        "general_conversation": 8
      }
    },
    {
      "name": "compact",
      "values": {
        "troubleshooting": 16,
        "code_engineering": 16,
        "technical_analysis": 12,
        "knowledge_lookup": 8,
        "general_conversation": 4
      }
    }
  ]
}
```

## 8. HNSW dependency assessment

The backend now pins `hnsw_rs = 0.3.5` in `backend/Cargo.toml` and uses its
construction, graph dump/reload, cosine distance, and `HnswIo` loading paths.
Artifact validation checks the pinned crate version and HNSW parameters. The actual
project toolchain build and offline dependency-cache compatibility still require a
successful `cargo check --locked --offline` in the user's environment. IVF-PQ remains
a separate candidate because it requires deterministic centroid training and
quantization metadata; it must not be conflated with HNSW.

The HNSW implementation is now integrated into the default Knowledge Retriever when
an embedding provider and matching Embeddings JSONL are available. Exact-vs-ANN
measurements and production recall acceptance remain unavailable until the benchmark
suite runs successfully on the active real Generation.


## 9. Exact-vs-ANN benchmark evaluator foundation

`backend/src/ann_evaluation.rs` now contains a dependency-free metric evaluator for paired per-query Exact and ANN result sets. It reports neighbor Recall@K (ANN overlap with Exact) separately from labeled retrieval Recall@K (relevant source coverage), plus p50/p95 query latency. Build duration, resident memory, and artifact size are optional measurements and remain null until the benchmark runner supplies measured values.

This module is a metric calculation foundation, not an ANN implementation or a benchmark runner. It does not construct HNSW, access the active Generation, read embedding files, or claim measured performance. The next integration step is to run both indexes against the same embedded queries and pass their measured outputs into this evaluator.

### HNSW compatibility gate

The version comparison is now more specific. `hnsw_rs 0.3.5` declares Edition 2024 and depends on `rand 0.9`, `bincode 1.3`, `indexmap >=2.11`, and the other runtime crates listed in its normalized manifest. Edition 2024 itself is supported from Rust 1.85, so the project's reported Rust 1.88 is new enough for the edition requirement; however, the crate does not declare an explicit `rust-version`, and the full resolved dependency graph still needs validation. `hnsw_rs 0.3.5` updates to `rand 0.10` and other newer dependencies, while docs.rs built it using Rust 1.101 nightly. Therefore 0.3.5 is the preferred pinned candidate for a controlled Rust 1.88 compatibility attempt, not yet an approved dependency. The required gate remains: add it in a matching environment, regenerate `backend/Cargo.lock` with Cargo, then run `cargo check --locked --offline` and tests. No dependency was added and `backend/Cargo.lock` remains unchanged.

IVF-PQ remains unimplemented and separate: it needs deterministic training samples, centroid/codebook metadata, quantization and reconstruction validation, and its own exact-neighbor and relevance evaluation.


## 10. ANN artifact provenance contract

`backend/src/ann_artifact.rs` defines the versioned manifest and atomic directory
publisher. `backend/src/ann_hnsw.rs` now builds the graph/data payloads, streams the
point-to-Chunk mapping, hashes all payloads, writes the manifest last, validates the
staged artifact, and atomically renames it into a unique immutable artifact directory.
Existing artifacts are not overwritten. Cached artifacts are checked against the
current Embeddings JSONL fingerprint at Generation load; expensive checks are not run
on every query.

## 11. Golden Dataset bootstrap when no reviewed dataset exists

A reviewed Golden Dataset is not assumed to exist. The initial bootstrap must not label
Exact results as ground truth. Use a two-stage process:

1. **Unlabeled paired Query Set:** create a versioned, immutable list of representative
   questions from actual CRAI usage domains (Windows/AD, Linux, Rust/C++, networking,
   security, and general knowledge). Run every query against the same active Generation
   and the same query embedding. Persist the query text, stable query ID, Generation ID,
   Embedding Model ID, dimensions, K, and query-set fingerprint. This is sufficient for
   ANN-vs-Exact neighbor agreement and latency comparisons, but not relevance claims.
2. **Human-reviewed relevance labels:** for each query, inspect candidate source chunks
   and record relevant stable Chunk IDs with a short rationale. Keep labels separate
   from retrieval output so Exact is not treated as the oracle for relevance. Track
   label status (unreviewed, reviewed, disputed) and reviewer timestamp.

The initial Query Set may be small (for example, 30-50 queries) and should cover Korean
and English, short and long questions, exact error strings, conceptual questions, code
implementation requests, and ambiguous/low-frequency terminology. Do not fabricate
queries as if they were user history. Synthetic cases must be marked as synthetic.

Suggested JSONL case shape:

```json
{
  "schema_version": 1,
  "query_id": "rust-ownership-001",
  "query": "Rust에서 Vec의 소유권과 realloc 동작을 설명해줘",
  "language": "ko",
  "domain": "rust",
  "origin": "synthetic",
  "generation_id": "immutable-generation-id",
  "embedding_model_id": "configured-model-id",
  "dimensions": 1024,
  "k": 10,
  "relevant_chunk_ids": [],
  "label_status": "unreviewed",
  "label_rationale": null
}
```

The dimensions and identifiers above are illustrative placeholders, not CRAI runtime
values. A dataset validator must reject mixed generations/models/dimensions, duplicate
query IDs, empty questions, malformed labels, and references to Chunk IDs absent from
the bound generation. The first benchmark report must explicitly state that relevance
metrics are unavailable while all labels are empty or unreviewed.

Keep the Query Set and reviewed Golden Dataset as separate artifacts. This allows
repeatable latency and neighbor-recall measurements immediately, while relevance
evaluation grows only as labels are reviewed.

## 12. HNSW 0.3.5 implementation gate and lifecycle

The repository pins `hnsw_rs = 0.3.5` in `backend/Cargo.toml`. Its published crate documentation
describes cosine-distance support, parallel insertion/search, and a two-file dump/reload
format (`.hnsw.graph` and `.hnsw.data`). CRAI must keep these crate payloads inside a
private staging directory and publish the containing directory only after both files
and the CRAI manifest have been flushed and verified.

**Important upstream caveat:** the upstream Changes.md for 0.3.5 records a reverse-edge
management fix in 0.3.5 and says it affected retrieval capacity through `Hnsw::search`.
This does not silently change the requested pin, but it means 0.3.5 must pass a recall
regression suite against the exact index before any production use. The 0.3.5 pin is an
evaluation candidate, not a production recommendation.

### Required build/reload lifecycle

1. Open the active Generation's `embeddings.jsonl` read-only. Do not deserialize into
   the existing mutable embedding cache and do not call any generation/checkpoint writer.
2. Stream each record, validate unique Chunk ID, model ID, declared dimension, finite
   vector values, and exact chunk coverage. Compute the source file SHA-256 during the
   same read pass. Record only stable Chunk IDs as HNSW point IDs; keep an explicit
   point-ID-to-Chunk-ID mapping if the crate requires integer point IDs.
3. Build the HNSW graph in a new unique staging directory under the ANN artifact root.
   Never place staging files under the active Generation or checkpoint directories.
4. Dump the crate graph/data files. Compute SHA-256 for both payloads, create the
   CRAI manifest, flush files, then publish the completed staging directory under a
   unique immutable artifact name. A pre-existing artifact name is a hard error.
5. On process startup, read the manifest first, validate Generation ID, model ID,
   dimensions, vector count, source embedding fingerprint, crate version, distance,
   and graph parameters. Verify both payload checksums before calling the crate reload
   API. Keep the HNSW I/O owner alive for as long as the reloaded graph may borrow mmap
   data; declaration/drop order is part of the safety contract.
6. Embed each benchmark query exactly once. Pass the same `&[f32]` query vector to
   Exact and HNSW. Exclude embedding latency from both retrieval timings, or include it
   in both, never one only. Preserve the same Generation and K.
7. Keep ANN opt-in. A failed checksum, stale manifest, failed reload, or failed
   compatibility check disables ANN and leaves Exact retrieval untouched.

The crate documentation explicitly notes that `HnswIo` may own mmap-backed data and
must outlive the reloaded HNSW object. It also documents the graph/data two-file dump
format. The implementation must preserve this lifetime ordering rather than returning
a graph detached from its I/O owner.


## Runtime HNSW evaluation API

The ANN evaluation endpoints remain separate from user-facing search evaluation.
The default Knowledge Retriever now attempts HNSW initialization automatically when
an embedding provider is configured and the active Generation has an Embeddings JSONL.
If ANN artifact validation fails or no usable Chunk IDs map to the Generation, the
Retriever remains available with BM25-only fallback. Unknown stale Chunk IDs are
filtered before RRF; valid mapped vectors remain usable.

- `GET /api/evaluation/ann/status`: reports active Generation, provider configuration, source-file presence, and whether a generation-scoped artifact directory exists. This is intentionally a cheap metadata check; it does not scan or hash the embedding corpus.
- `POST /api/evaluation/ann/bootstrap-query-set`: scans the active Generation's embedding metadata and Chunk IDs, then writes a new immutable 40-query synthetic starter set. All labels begin as unreviewed.
- `POST /api/evaluation/ann/build`: reads the active Generation's `embeddings.jsonl` without modifying it and publishes a separate immutable HNSW artifact under `Knowledge/ANNArtifacts`.
- `POST /api/evaluation/ann/labels`: validates human-supplied relevant Chunk IDs against the active Generation and publishes a new immutable Query Set version. It never labels Exact results as ground truth.
- `POST /api/evaluation/ann/run`: embeds each query once, passes the same query vectors to Exact and HNSW, and persists a paired benchmark report.

Synthetic unreviewed queries contribute Neighbor Recall@K and latency only. Relevance Recall@K is available only for human-reviewed cases. HNSW 0.3.5 remains a candidate dependency and requires real-corpus recall regression before adoption; upstream 0.3.5 release notes report a reverse-edge retrieval fix, so the 0.3.5 candidate must not be assumed production-safe. ANN is disabled by default. Set `CRAI_KNOWLEDGE_ANN_ENABLED=1` only after explicitly building and validating an artifact.


## 13. Current implementation status (2026-11-24)

The following implementation has been committed to `master`:

- **Disk-backed BM25:** the existing tokenizer is reused unchanged, including Korean
  bigrams and technical identifier splitting. Posting lists and document frequencies
  live in SQLite; query scoring and Top-K selection execute in SQLite. A parity test
  compares IDs, ordering, and scores against the original in-memory `Bm25Index`.
- **Chunk lookup:** every Chunk ID and source JSONL byte range is stored separately
  from lexical documents. This preserves vector lookup for Chunks with no lexical
  tokens and loads only selected Chunk bodies.
- **HNSW integration:** the default Retriever uses the HNSW artifact and on-disk
  point-to-Chunk mapping. Embedding source provenance and pinned HNSW parameters are
  checked when a Generation is loaded. RRF remains the hybrid fusion strategy.
- **Generation lifecycle:** Chunk generation is built under a private staging
  directory, validated, and renamed to an immutable Generation directory. The active
  pointer is flushed to a unique temporary file and atomically replaced only after the
  new Retriever loads. Previous Generation directories remain available.
- **Recovery:** abandoned Generation, ANN, and BM25 staging artifacts older than
  seven days are cleaned during the next startup/build path. Corrupt BM25 artifacts
  are quarantined rather than overwritten.
- **Concurrency:** pipeline builds are serialized by the backend pipeline mutex;
  active Retriever replacement uses an RwLock, and old Generation files are retained
  so in-flight readers can finish. SQLite access is currently serialized through one
  connection mutex per Retriever. HNSW build preflight logs the raw f32 vector payload
  lower bound and supports `CRAI_MAX_HNSW_BUILD_VECTOR_BYTES` as an optional rejection
  threshold; graph overhead is additional.

**Not yet proven:** Rust compilation, the added unit tests, full real-corpus BM25 parity,
HNSW Recall@K, cold/warm query latency, peak RAM during HNSW construction, and concurrent
build/query behavior on the actual Windows Knowledge volume.

The latest GitLab pipeline attempt failed with `ci_quota_exceeded` before either job
started (`started_at = null`). This is an infrastructure quota failure, not a Rust
compiler or test failure, and it provides no validation result.

## 13. Additional regression coverage added on master

The following regression cases have been added to the Rust test suite:

- Disk BM25 parity against the in-memory BM25 implementation for Korean Bigram,
  CamelCase, Snake_case, explicit identifiers, repeated terms, result ordering,
  and floating-point score equality.
- Lazy Chunk reads across UTF-8 multibyte content, CRLF line endings, and a final
  JSONL record without a newline. The loader also rejects a record whose ID no
  longer matches the requested Chunk after an unexpected source-file mutation.
- Four concurrent full Generation builds against the same source root. Each
  successful build must publish a unique complete Generation directory and leave
  no staging directory behind.
- Existing tests cover BM25 concurrent readers, ANN stale-ID filtering,
  malformed embedding fallback, Generation activation pointer preservation,
  abandoned staging recovery, and RRF duplicate handling.

- ANN mapping validation now counts duplicate Chunk IDs separately and rejects
  duplicate mappings instead of treating repeated valid IDs as complete coverage.
- Retriever integration fixtures exercise Korean phrase retrieval, native API
  identifiers, and Snake_case identifiers through the full disk-backed BM25 path.

These tests are committed regression coverage, not evidence of successful
execution. The latest GitLab jobs were rejected before runner startup with
`ci_quota_exceeded`; no compiler or test process ran.

## 14. Windows HNSW memory measurement

The repository includes `backend/evaluation/measure-hnsw-windows.ps1` to sample
the CRAI backend process while a real Generation is loaded and HNSW queries run.
Start the backend and complete one cold query before sampling, then run a warm
query workload during the capture window.

Example from an elevated or ordinary PowerShell session with access to the
backend process:

```powershell
$backend = Get-Process | Where-Object { $_.ProcessName -match 'crai|backend' }
$backend | Select-Object Id, ProcessName, WorkingSet64, PrivateMemorySize64

.\backend\evaluation\measure-hnsw-windows.ps1 `
  -ProcessId <BACKEND_PID> `
  -DurationSeconds 600 `
  -IntervalSeconds 1 `
  -OutputPath .\hnsw-memory.csv
```

The CSV records UTC timestamp, Working Set, Private Bytes, Virtual Bytes, and
Paged Memory. Compare idle baseline, cold artifact load, warm query, and sustained
query phases. Working Set is resident memory, while Private Bytes is committed
private memory; neither alone is a complete measure of memory-mapped file
residency. For a production acceptance run, also capture Windows Performance
Monitor counters for the process and system commit, record the Generation ID,
embedding model, vector count, dimensions, artifact size, and query workload.

Do not treat the raw-vector preflight estimate as a peak-RAM limit. HNSW graph
overhead, allocator fragmentation, mapped pages, SQLite cache, and other backend
workloads must be included in the measured peak. Run this on the target Windows
host with the actual active Generation before enabling large HNSW builds by
default.


## 15. Evaluation and fault-injection tooling added

PowerShell tooling under `backend/evaluation/` now provides:

- `run-retrieval-golden.ps1`: runs the existing Evaluation API in BM25,
  Vector-only, Hybrid, and Planned Hybrid modes; checks dataset fingerprint,
  active Generation ID, and top-k consistency; and compares saved reports.
- `benchmark-large-corpus.ps1`: repeats BM25/Hybrid evaluation runs and
  records end-to-end wall-clock p50/p95 plus Recall@K, Precision@K, MRR, and
  nDCG@K. This is an API workload benchmark, not a SQLite microbenchmark.
- `stress-knowledge-query.ps1`: concurrent Korean/technical query load with
  completion/error counts and p50/p95/p99 latency.
- `stress-generation-build.ps1`: concurrent requests from multiple backend
  processes sharing an isolated Knowledge root, with active-pointer convergence
  checks.
- `inject-generation-crash.ps1` and `verify-generation-recovery.ps1`: controlled
  backend termination after the Generation-built log marker and post-restart
  verification of the durable pointer against the in-memory Retriever source path.
- `measure-hnsw-windows.ps1`: Windows process memory sampling.

The API build/activation path now holds a per-Knowledge-root exclusive lease at
`State/knowledge-build.lock` for the complete build, embedding, Retriever-load,
and activation transaction. A competing backend process receives HTTP 409.
The lease includes an owner PID; a subsequent build request can quarantine and
remove a lock whose owner process is no longer present. Unit tests cover
same-process exclusion, release on Drop, and stale-owner recovery.

These tools and tests are implementation, not execution evidence. The 10,000
Chunk parity fixture is synthetic and does not replace a real multi-million-Chunk
Corpus comparison. Crash injection, Windows mmap memory sampling, real Golden
Dataset scoring, and multi-process contention still require execution on the
target Windows environment using an isolated copy of the user's Knowledge data.


## Incremental HNSW artifact build

The append-only incremental builder is exposed separately from the full build endpoint:

- `POST /api/evaluation/ann/build-incremental`
- `POST /api/evaluation/ann/build` remains the full immutable rebuild path.

The incremental endpoint selects the largest existing artifact for the configured embedding model whose vector count is smaller than the active Generation. It derives the candidate delta from the active Generation's embedding JSONL suffix and delegates prefix, suffix, model, dimension, source fingerprint, and graph point-count checks to the incremental artifact builder.

Incremental publication is allowed only when the current embedding source is exactly the selected base source followed by the delta records. Reordered, edited, or deleted records are not treated as append-only updates. If no candidate passes those checks, the endpoint returns a conflict and instructs the caller to use the full build endpoint. The base artifact remains immutable; the new artifact is published as a separate directory.

This is an explicit opt-in build operation. It does not automatically switch the default retrieval backend or run as part of every Knowledge sync. Recall and peak-memory measurements remain separate evaluation tasks.


## 6. Answer Quality Evaluation 확장

Answer Evaluation API는 정답 Claim Coverage만 계산하는 도구가 아니다. 응답 데이터에는 모델 식별자와 구조화된 Claim/Reasoning 정보를 함께 전달한다.

- `model_id`: 모델별 결과 집계 키. 동일 Dataset/Case를 여러 모델이 각각 응답하면 모델별 Coverage, Claim Precision, Citation ID Validity, Unsupported Claim Rate 및 Reasoning Structure Validity를 비교한다.
- `expected_claim_id`: 관측 Claim을 Dataset의 정답 Claim에 명시적으로 연결한다. 지정된 ID는 반드시 해당 Case의 정답 Claim이어야 한다.
- `reasoning_steps`: 각 단계의 고유 ID, 선행 단계(`depends_on`), 뒷받침하는 정답 Claim ID(`supports_claim_ids`)를 기록한다. 누락된 참조와 순환 의존성을 검출한다. 이는 외부에서 검증 가능한 근거·전제 그래프이며 모델의 비공개 Chain-of-Thought를 수집하는 용도가 아니다.
- `mutually_exclusive_claim_groups`: 동시에 참이라고 주장할 수 없는 Claim ID 그룹이다. 응답에서 그룹의 Claim을 둘 이상 명시적으로 주장하면 구조적 모순으로 집계한다.
- `claim_reviews`: 별도 Reviewer가 Claim별로 `supported`, `contradicted`, `insufficient_evidence`, `unverifiable` 중 하나를 기록한다. Reviewer Model ID는 Answer Model ID와 달라야 하며, `supported`와 `contradicted` 판정에는 실제 Citation ID가 필요하다.

이 검사는 추론 그래프의 구조적 무결성과 사전에 정의한 배타 조건을 검증한다. 독립 Reviewer 결과가 제공되면 그 결과를 집계하지만, Reviewer가 실제로 독립적이거나 판정이 옳은지를 시스템이 증명하지는 않는다. 자연어 의미 모순, 전제의 진실성, 복잡한 수학·논리 추론의 정답 여부를 자동 보장하지 않는다.

### Evidence Gate

Knowledge 응답의 `crai_evidence_gate`는 잘못된 Citation ID 또는 약한 어휘적 근거 신호가 있으면 `review_required`를 반환한다. 이 Gate는 현재 경고 전용이며 답변 생성을 차단하지 않는다. 출처와 문장의 어휘적 일치가 의미적 함의를 증명하지 않으므로, `evidence_linked_semantics_unverified`도 정답 승인으로 해석하면 안 된다.

### 모델 비교 규칙

1. 같은 Dataset Version/Fingerprint와 Case ID를 사용한다.
2. 각 응답에 정확한 `model_id`를 기록한다.
3. 동일 Case에 대해 모델별 응답을 각각 제출한다.
4. 모델 간 비교는 같은 Case 집합에 대한 결과만 비교한다.
5. 검색 결과/Generation이 다르면 Answer Model 비교와 Retrieval 비교를 분리해 기록한다.


독립 Claim Review 예시:

~~~json
{
  "claim_id": "claim-001",
  "reviewer_model_id": "gemma-reviewer-v1",
  "verdict": "contradicted",
  "evidence_ids": ["K2"]
}
~~~

Reviewer는 Answer Model과 구분된 Runtime/Model이어야 한다. API는 ID의 형식적 구분과 Citation ID 존재 여부를 검사하지만, 실제 프로세스 분리·모델 가중치 독립성·Reviewer의 판정 품질은 별도 운영/Benchmark에서 검증해야 한다. `insufficient_evidence`는 환각 확정이 아니라 근거 부족이며, `contradicted`와 분리해 집계한다.


현재 `POST /api/evaluation/answers/run`은 모델을 직접 호출하지 않는다. 동일한 Case Set을 각 모델과 독립 Reviewer로 실행해 얻은 응답/판정 레코드를 받아 점수화하는 API다. 모델 실행, Reviewer Runtime 격리, Prompt/Generation 통제는 별도의 실행 Orchestrator가 담당해야 한다. 이 API의 모델 비교는 각 모델이 Dataset의 모든 Case에 대해 응답을 제출하도록 강제해 불균형 표본 비교를 거부한다.
