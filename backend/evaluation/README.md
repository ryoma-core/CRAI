# CRAI Evaluation Harness

The Evaluation Harness records and compares real execution behavior. The primary answer-quality signal is explicit user feedback on CRAI answers, linked to immutable run context and answer/evidence history. AI Reviewer findings are advisory only and never count as ground truth or user approval.

This document describes both retrieval evaluation and end-to-end answer-accuracy evaluation. The answer-accuracy target is a **500-case Human Gold Dataset** spanning C++, Rust, Linux, Windows Internals, Active Directory, and CRAI implementation. The target is not considered complete merely because 500 questions exist: each case needs human-authored expected claims, required source paths, and inspectable evidence from the intended Knowledge corpus. LLM Reviewer output must never be promoted to ground truth. The 500-case dataset has not been supplied or validated in this repository yet; do not fabricate labels to fill the count. Dataset paths are relative to `Knowledge/Sources`; the evaluator normalizes case/slash differences and strips absolute `Knowledge/Sources` prefixes, including Windows extended-length paths.

## Dataset format

Place JSON files in the directory configured by `CRAI_EVALUATION_DATASET_DIR`
(default: `%CRAI_HOME%\\Data\\Evaluations\\Datasets`).

```json
{
  "version": "1.0",
  "cases": [
    {
      "id": "AD-001",
      "question": "How does Active Directory locate a domain controller?",
      "expected_sources": [
        "Windows/ActiveDirectory/DNS-and-SRV-Records.md"
      ]
    }
  ]
}
```

Use real paths from your own Knowledge corpus. Do not use this illustrative path
as a label unless that file exists in the indexed corpus. Keep dataset versions
stable while comparing retrieval modes; increment the version when labels or
questions materially change.

## Run a benchmark

Run the same dataset twice with the same `top_k`:

```powershell
$body = @{
  dataset_file = "retrieval-v1.json"
  top_k = 5
  retrieval_mode = "bm25"
} | ConvertTo-Json

$bm25 = Invoke-RestMethod -Method Post -Uri "http://127.0.0.1:8080/api/evaluation/run" -ContentType "application/json" -Body $body

$body = @{
  dataset_file = "retrieval-v1.json"
  top_k = 5
  retrieval_mode = "hybrid"
} | ConvertTo-Json

$hybrid = Invoke-RestMethod -Method Post -Uri "http://127.0.0.1:8080/api/evaluation/run" -ContentType "application/json" -Body $body
```

The supported modes are `bm25`, `vector_only`, `hybrid`, and `planned_hybrid`. Run all four against the same dataset file, top_k, and active generation for a controlled comparison. Vector-only requires a ready vector index and never silently substitutes BM25. The default mode is `hybrid`, preserving the previous API behavior. Each report
records its `retrieval_mode`, dataset version, generation ID, top-k, per-case
rankings, Recall@K, Precision@K, MRR, and nDCG@K.

## Compare reports

Use the filenames returned in each response's `report_path`:

```powershell
$compare = @{
  baseline_file = [System.IO.Path]::GetFileName($bm25.report_path)
  candidate_file = [System.IO.Path]::GetFileName($hybrid.report_path)
} | ConvertTo-Json

Invoke-RestMethod -Method Post -Uri "http://127.0.0.1:8080/api/evaluation/compare" -ContentType "application/json" -Body $compare
```

The comparison response identifies both retrieval modes and reports metric deltas. Repeat comparisons with BM25-only as the baseline and each of Vector-only, Hybrid, and Planned Hybrid as candidates. Keep the dataset fingerprint, top_k, and generation identical across all four runs.
A positive delta means the candidate improved that metric. A regression flag is
raised if any tracked metric decreases.

## Interpretation

- Recall@K: fraction of relevant source documents retrieved.
- Precision@K: fraction of the top K source slots that are relevant.
- MRR: reciprocal rank of the first relevant source, averaged over cases.
- nDCG@K: ranking quality with higher weight for relevant sources near the top.

Run comparisons against the same active Knowledge generation. If the generation
or dataset labels change, treat that as a separate benchmark rather than a direct
retrieval-mode comparison.


## Optional retrieval relevance datasets

A relevance dataset can be useful when a specific retrieval change needs a controlled offline comparison. It is a separate artifact from the 500-case Human Gold Dataset: source relevance labels evaluate retrieval, while human adjudication of complete generated answers evaluates end-to-end correctness.

- Build the answer-accuracy dataset toward 500 human-reviewed cases; record progress by domain and label completeness.
- Do not write expected answer claims or verdicts merely to make a benchmark pass.
- If an experiment uses `expected_sources`, record who supplied the relevance judgments, the corpus/Generation fingerprint, and the dataset version. Treat the result as scoped to that experiment.
- A path existence check proves only that a file is present in the corpus. It does not prove that the file is relevant or that an answer is correct.
- User feedback from actual CRAI sessions is stored separately from offline relevance labels. Never silently convert either one into the other.

The existing `run-retrieval-golden.ps1` filename is retained for compatibility. Its name does not make a Golden Dataset mandatory; it runs only when the operator supplies an optional relevance dataset.

## Workspace semantic and patch evaluation

The Rust unit fixtures in `backend/src/semantic_analysis.rs`,
`backend/src/workspace_scanner.rs`, `backend/src/patch_engine.rs`, and
`backend/src/workspace_evaluation.rs` cover parser extraction, dependency
resolution, graph node identity, patch integrity, approval gating, and rollback
safety.

Run them from `backend/`:

```bash
cargo test semantic_analysis
cargo test workspace_scanner
cargo test patch_engine
cargo test workspace_evaluation
```

### Acceptance thresholds

| Area | Metric / assertion | Minimum |
|---|---|---:|
| Parser coverage | All committed language fixtures parse | 100% |
| Symbol extraction | Aggregate symbol Recall | 0.75 |
| Per-language symbol extraction | Fixture Recall | 0.50 |
| Dependency graph | Dependency Precision | 0.75 |
| Dependency graph | Dependency Recall | 0.75 |
| Patch proposal | Original/proposed SHA-256 integrity | Exact match |
| Patch approval | Apply without approved state | Must reject |
| Patch concurrency | Second operation lock for same proposal | Must reject |
| Rollback | File changed after apply | Must reject |
| Diff generation | Empty-file ranges and missing final newline | Correct unified diff markers |

The parser and dependency fixtures are deterministic unit tests, not a claim of
compiler-grade name resolution. C++ overloads, macro expansion, template
instantiation, dynamic dispatch, Python runtime imports, and platform-specific
include search paths remain outside the current static resolver's guarantees.

Patch lifecycle tests verify database audit triggers and exclusive operation
locks. End-to-end filesystem tests on both Windows and Linux are still required
before treating the Patch API as production-ready.


## Independent CRAI_Tester integration

The external CRAI_Tester repository provides independent backend/frontend build checks, read-only API smoke tests, workspace-evaluation fixtures, Domain/Cognitive checks, SQLite integrity checks, and optional Retrieval benchmarks. Its suite boundaries and the mutation-test isolation requirements are documented in [CRAI_TESTER_INTEGRATION.md](./CRAI_TESTER_INTEGRATION.md).


## Optional offline retrieval benchmark runner

The repository includes PowerShell runners that use the existing Evaluation API. They are opt-in diagnostics. The operator must supply a relevance dataset if source-relevance metrics are desired; no such dataset is required for Tier 0.

Run all retrieval modes and compare each against the first mode (BM25 by
default):

```powershell
.\backend\evaluation\run-retrieval-golden.ps1 `
  -DatasetFile .\retrieval-golden-v1.json `
  -TopK 10
```

The runner verifies that every mode used the same dataset fingerprint,
Generation ID, and top_k before accepting comparisons. It writes per-mode
reports and a summary JSON. Vector-only evaluation requires a ready ANN index.

## Large-corpus repeated benchmark

When an optional relevance dataset is available, repeated runs can compare the same cases under controlled conditions. This retrieval-only experiment does not replace the separate 500-case Human Gold Dataset or its answer-level human adjudication. The script repeats
each mode to capture end-to-end Evaluation API wall time, p50/p95 across runs,
and average Recall@K, Precision@K, MRR, and nDCG@K:

```powershell
.\backend\evaluation\benchmark-large-corpus.ps1 `
  -DatasetFile .\retrieval-golden-v1.json `
  -TopK 10 `
  -Repeats 5 `
  -Modes bm25,hybrid `
  -OutputPath .\large-corpus-benchmark.json
```

This measures the API evaluation workload, not a pure SQLite query microbenchmark.
Run once after backend startup (cold) and again after warm-up, and record
Generation ID, source file count, Chunk count, Embedding count, and artifact
sizes alongside the report. BM25 parity against the legacy in-memory scorer is
covered by deterministic Rust tests, including a 10,000-Chunk synthetic parity
regression; a multi-million-Chunk parity run still requires an actual
representative corpus and sufficient memory for the reference implementation.

## Concurrent Query stress

Create a UTF-8 text file with one representative Korean or technical query per
line, then run:

```powershell
.\backend\evaluation\stress-knowledge-query.ps1 `
  -BaseUrls http://127.0.0.1:8080 `
  -QueriesFile .\knowledge-queries.txt `
  -Workers 8 `
  -RequestsPerWorker 250 `
  -TopK 5 `
  -OutputPath .\query-stress.json
```

For multi-process query load, pass multiple backend URLs. Each worker records
completed/failed requests and latency; p50/p95/p99 are calculated from successful
responses. Empty result counts are reported separately and are not automatically
classified as errors.

## Multi-process Generation build contention

This test mutates the Knowledge Generation and must only be run against an
isolated test Knowledge root shared by at least two backend processes. Do not
run it against the production Knowledge root or while users are querying:

```powershell
.\backend\evaluation\stress-generation-build.ps1 `
  -BaseUrls http://127.0.0.1:8080,http://127.0.0.1:8081 `
  -Operation sync `
  -ConfirmSharedKnowledgeRoot
```

It issues concurrent build requests to independent backend processes and records
Generation IDs and post-build pointer validity. Different candidate Generation
IDs are normal. Every process must report a valid active Generation after
completion. The backend now acquires an exclusive `State/knowledge-build.lock`
lease before writing a Generation. A competing backend receives HTTP 409 rather
than entering the build/activation transaction. The lease records its owner PID;
on a later request, a lock whose owner process no longer exists is quarantined
and recovered. The stress runner verifies that all backend processes converge
on one active pointer.

## Generation crash injection and restart verification

The crash injector is intentionally destructive: it force-terminates the
selected backend process after the log reports that a candidate Generation was
built, before embedding preparation / Retriever load / activation should finish.
Use an isolated Knowledge root and a disposable backend process only:

```powershell
.\backend\evaluation\inject-generation-crash.ps1 `
  -BackendProcessId <PID> `
  -BackendLogPath .\logs\backend.log `
  -KnowledgeRoot D:\CRAI-Test\Knowledge `
  -Operation sync
```

The script records the active pointer before and after termination. A preserved
pointer is evidence that this particular kill occurred before activation; a
changed pointer means the process reached activation before termination and the
run must be classified accordingly.

Restart the backend normally, then verify that the on-disk pointer, pipeline
status, and in-memory Retriever all refer to the same Generation:

```powershell
.\backend\evaluation\verify-generation-recovery.ps1 `
  -KnowledgeRoot D:\CRAI-Test\Knowledge `
  -Query "Windows kernel system call"
```

This checks the active manifest and Chunk aggregate and confirms the search API's
`chunks_file` belongs to the durable active Generation. It does not replace
repeated kill-at-each-phase tests or Windows filesystem power-loss testing.

### Knowledge Sync telemetry and reuse accounting

The Knowledge Sync response separates inventory, extraction, validation, aggregate
publication, and embedding work. Interpret the stage fields together with the
reuse flags; a zero duration does not necessarily mean a stage was unusually
fast.

Pipeline response fields:

- `source_bytes`: total logical size of the current supported source inventory.
  It is not a measure of bytes read during this Sync.
- `source_hash_bytes_read`: source bytes actually read to calculate SHA-256
  digests after cache misses or a forced hash audit.
- `hash_cache_hits` / `hash_cache_misses`: inventory entries whose digest
  was reused or recalculated.
- `extraction_reused`: Extraction artifacts came from an already published
  Generation. In this path `extraction_elapsed_ms` is zero because Extraction
  was not executed.
- `validation_elapsed_ms`: time spent validating the published Generation,
  including the Generation-reuse path.
- `aggregate_written`: whether this Sync wrote a new aggregate
  `chunks.jsonl`. When false, `aggregate_elapsed_ms` is zero because no
  aggregate write occurred.
- `reused_active_generation`: the active Generation already matched the
  current inventory and no new Generation was published.

Embedding response fields:

- `reused_embeddings`: current Chunk IDs whose vectors were reused from the
  previous Generation or restored checkpoints.
- `checkpoint_restored_embeddings`: vectors newly restored from durable
  embedding checkpoint shards. This is a subset of the vectors available for
  reuse, not an additional count to add to `reused_embeddings`.
- `generated_embeddings`: vectors generated by the embedding provider.
- `cache_restore_elapsed_ms`, `embedding_elapsed_ms`, and
  `artifact_write_elapsed_ms`: separately measured cache restoration,
  chunk scan/embedding, and final artifact publication durations.

For a true no-op Incremental Sync, expect `reused_active_generation=true`,
`extraction_reused=true`, and `aggregate_written=false`. The validation
duration remains meaningful because the active Generation is checked before it
is accepted. For a newly built Generation, expect `extraction_reused=false`
and `aggregate_written=true`. A published-but-not-yet-activated Generation
resume is also reported as Extraction reuse, but is not an active-generation
no-op.

Do not compare only `total_elapsed_ms`. Record the source inventory count,
`source_bytes`, `source_hash_bytes_read`, hash-cache hit ratio, added/modified/
unchanged/deleted counts, Chunk count, Embedding reuse/generated counts, and
stage durations. Compare runs only when the source inventory and embedding
model identity are known. The hash cache intentionally trades immediate
detection of same-size/same-mtime edits for lower I/O; use
`CRAI_KNOWLEDGE_FORCE_HASH=1` for a full source-hash audit.

## Recovery and large-corpus Sync verification

The following checks complement the unit-level journal/checkpoint recovery tests:

- `benchmark-knowledge-sync-repeat.ps1` calls the Incremental Sync endpoint
  repeatedly against an already valid active Generation. It records each
  response's inventory, extraction, validation, aggregate, embedding reuse,
  and optional backend process memory snapshots. A no-op contract violation
  (Generation changed, Extraction/Aggregate ran, source changes were reported,
  or new embeddings were generated) exits with code 2.
- `verify-generation-recovery.ps1` checks that the durable active pointer,
  pipeline status, and in-memory Retriever all resolve to the same Generation.
- `stress-generation-build.ps1` checks concurrent build contention across
  independent backend processes sharing one Knowledge root.

Run the repeat benchmark only after an initial Sync has completed and the
active Generation is valid:

```powershell
.\benchmark-knowledge-sync-repeat.ps1 -BaseUrl http://127.0.0.1:8080 -Repeats 5 -BackendProcessId <backend-pid>
```

The script samples Working Set, Private Bytes, and Virtual Bytes every 200 ms by default while each Sync request is active, and records sampled peaks plus before/after snapshots. This is an observed sampled peak, not an exact OS high-water mark; short spikes between samples can be missed. Keep the source inventory, model identity, worker count, and machine load fixed when comparing runs.

The pipeline unit tests also cover partial-staging resume, completed document
checkpoint reuse, changed-source checkpoint invalidation, torn journal-tail
repair, and active-pointer preservation. The incremental mutation regression
covers one modified file, one renamed file, one deleted file, and one unchanged
file, asserting the exact added/modified/unchanged/deleted counts and resulting
manifest paths.

A guarded process-kill harness is provided as `test-knowledge-sync-crash.ps1`.
It requires an explicit confirmation switch, a local-only backend URL, an
explicit PID, a dedicated Knowledge root containing `.crai-isolated-test-root`,
and an exact match between that root and the API-reported backend root. It
forcibly terminates only the supplied backend PID while an Incremental Sync
request is in flight. It does not restart the backend: restart it manually with
the same `CRAI_KNOWLEDGE_DIR` and `CRAI_KNOWLEDGE_SOURCE_DIR`, then run
`verify-generation-recovery.ps1`. Compare resumed document and Embedding
reuse/generated counts with the pre-crash run. Never point this harness at the
production Knowledge root or production backend. Do not infer exactly-once
Extraction from Chunk totals alone; use checkpoint resume counts and per-document
checkpoint/journal evidence.

## HNSW library version

The production dependency is pinned to `hnsw_rs = 0.3.5`. Its upstream
change log records a reverse-edge management fix that affected point retrieval
through `Hnsw::search`. The ANN manifest pins the library version so artifacts
built with a different implementation are rejected and rebuilt instead of being
silently reused. Existing 0.3.4 artifacts are therefore not accepted by the
0.3.5 runtime.

The repository lockfile must be regenerated with the pinned dependency before a
`--locked` build can be considered reproducible. A lockfile refresh and a
successful Windows build are still required validation gates.

## HNSW rebuild and embedding reuse

Embedding generation can reuse previous-generation vectors by stable Chunk ID and
embedding-model identity. The ANN builder also has an append-only incremental path:
it validates that the current embedding source preserves the base artifact's exact
prefix, inserts only the new suffix vectors, and publishes a new immutable artifact.
The base artifact is never modified. If chunks were modified, deleted, or reordered,
the prefix validation rejects the incremental path and the API safely falls back to
a full rebuild.

The incremental path still reloads the base HNSW graph into memory and serializes
the updated graph into a new artifact. It therefore avoids re-inserting old vectors,
but it does not avoid full-graph memory residency, graph serialization, or copying
the Chunk ID mapping. Measure those costs separately before claiming near-constant
incremental build time. The raw vector-byte preflight remains only a lower bound,
not a hard process-memory limit.

The current HNSW builder streams Embeddings JSONL records but keeps the HNSW
construction graph resident in process memory. The raw vector-byte preflight is
only a lower bound; it is not a hard process-memory limit.

## Windows HNSW memory capture

Use `measure-hnsw-windows.ps1` during cold artifact load and sustained query
workloads. Capture at least 10 minutes and compare Working Set, Private Bytes,
and Virtual Bytes. The profiler samples the backend process only; correlate it
with system commit, memory-mapped file counters, HNSW artifact size, dimensions,
and vector count from Windows Performance Monitor for a production conclusion.


## Deterministic Answer Domain Coverage

The backend exposes `GET /api/evaluation/answers/domain-coverage` as the
runtime source of truth for deterministic verifier coverage. It lists only
implemented check kinds and explicitly reports limitations. Unsupported kinds
are rejected during dataset validation; sandbox/toolchain-unavailable results
must be counted as unavailable, never as passed.

The current registry covers arithmetic, unit conversion, configuration
key/value assertions, code compilation, and code execution. It does not claim
general semantic correctness, premise verification, network protocol
correctness, operating-system behavior, or arbitrary configuration semantics.
Add a verifier kind only with an independently computed oracle and positive,
negative, boundary, malformed-input, and unavailable-environment tests.

## Answer Quality 평가

기존 `POST /api/evaluation/answers/run`은 Claim Coverage와 Citation 구조를 계산한다. 다음 필드를 사용하면 모델별 품질과 추론 그래프 구조도 비교할 수 있다.

- 응답의 `model_id`는 예: `qwen3-8b-q4km`, `gemma-3-12b`처럼 실제 실행 모델을 구분한다.
- 각 관측 Claim에 `expected_claim_id`를 넣어 정답 Claim과 명시적으로 연결한다. 이 연결이 없으면 기존 lexical matching 경로를 사용한다.
- `reasoning_steps`는 `id`, `depends_on`, `supports_claim_ids`를 포함한다. 알 수 없는 의존성/Claim 참조 및 순환 그래프를 검출한다.
- Dataset Case의 `mutually_exclusive_claim_groups`는 상호 배타 Claim 그룹을 정의한다. 해당 Claim을 둘 이상 함께 주장하면 모순으로 집계한다.

예시 요청의 응답 객체:

~~~json
{
  "case_id": "case-001",
  "model_id": "qwen3-8b-q4km",
  "answer": "...",
  "claims": [
    { "text": "...", "expected_claim_id": "claim-001", "citation_ids": ["K1"] }
  ],
  "citation_sources": [
    { "id": "K1", "source_path": "Windows/ActiveDirectory/example.md" }
  ],
  "reasoning_steps": [
    { "id": "step-1", "depends_on": [], "supports_claim_ids": ["claim-001"] },
    { "id": "step-2", "depends_on": ["step-1"], "supports_claim_ids": ["claim-002"] }
  ]
}
~~~

동일 Dataset에 대해 각 모델의 응답을 제출하면 `model_comparison`에 모델별 평균 지표가 기록된다. 동일 Case 집합, Dataset Fingerprint, Retrieval Generation을 고정하지 않으면 모델 간 점수 비교는 유효하지 않다.

**한계:** Reasoning 검사는 그래프 참조/순환 및 사전 선언한 상호 배타 Claim을 검사하는 구조적 검사다. 자연어 논리 모순과 의미적 함의는 판정하지 않는다. `crai_evidence_gate`도 현재는 경고 전용이며, 의미 검증이 완료된 답변으로 승인하지 않는다.


독립 Reviewer 결과는 각 응답의 `claim_reviews`에 전달한다. Answer Model과 다른 `reviewer_model_id`를 사용해야 한다. `supported` 및 `contradicted` 판정은 검증 가능한 `evidence_ids`를 반드시 포함한다. `insufficient_evidence`와 `unverifiable`는 별도 비율로 집계되며, 근거 부족을 곧바로 환각으로 취급하지 않는다.

~~~json
{
  "claim_id": "claim-001",
  "reviewer_model_id": "gemma-reviewer-v1",
  "verdict": "supported",
  "evidence_ids": ["K1"]
}
~~~

Reasoning Steps는 모델의 비공개 Chain-of-Thought가 아니라, 외부 검증이 가능한 전제/근거/결론 연결 정보만 기록한다. Reviewer 결과 역시 자동으로 참이 되는 것은 아니며 Reviewer 품질 자체를 별도 Benchmark로 평가해야 한다.


중요: 이 API는 모델을 직접 실행하는 벤치마크 러너가 아니라, 외부에서 수집한 Answer/Reviewer 결과를 평가하는 채점 API다. 비교 대상 모델마다 Dataset의 모든 Case에 대한 응답을 제공해야 하며, 빠진 Case가 있는 모델 비교는 거부된다. 실제 모델 실행 및 독립 Reviewer Runtime 자동 호출은 아직 별도 통합 작업이다.


## Live Answer Model Benchmark and Independent Reviewer

POST /api/evaluation/answers/benchmark runs real inference for each selected model,
then sends every generated atomic claim to a separately configured Reviewer runtime.
Unlike POST /api/evaluation/answers/run, this endpoint does not accept pre-generated
responses as its benchmark input.

Configure CRAI_ANSWER_BENCHMARK_MODELS as a JSON array owned by the backend
deployment:

~~~json
[
  {
    "model_id": "qwen3-8b",
    "runtime_url": "http://127.0.0.1:8081",
    "sha256": "<64-character model file SHA-256>"
  },
  {
    "model_id": "gemma-3-12b",
    "runtime_url": "http://127.0.0.1:8083",
    "sha256": "<64-character model file SHA-256>"
  }
]
~~~

Configure the independent Reviewer with CRAI_AGENT_CITATION_REVIEWER_URL,
CRAI_AGENT_CITATION_REVIEWER_MODEL, and
CRAI_AGENT_CITATION_REVIEWER_MODEL_SHA256 (or the corresponding
CRAI_AGENT_REVIEWER_* fallback variables). A benchmark model and Reviewer
must have different runtime URLs, model IDs, and SHA-256 fingerprints. The
backend probes /v1/models before inference and rejects an identity mismatch.
The configured SHA-256 values are deployment attestations; they are not remote
cryptographic proof of the weights currently loaded by a runtime.

## Chat Answer Gate

For normal /api/chat responses that include retrieved Knowledge citations, CRAI
extracts substantive sentence-level claim candidates and asks the independent
Citation Reviewer to judge entailment against the exact cited chunk text. The
reviewer also distinguishes supported, partially supported, unsupported,
contradicted, insufficient-evidence, and unverifiable claims. It also checks
whether two individually plausible claims are semantically incompatible. Missing
verdicts or a missing contradiction-check result are treated as incomplete review.
Project Evidence continues to use the existing project claim reviewer.

Configure the selected primary model fingerprint with CRAI_PRIMARY_MODEL_SHA256
(or CRAI_AGENT_ARCHITECT_MODEL_SHA256 / CRAI_MODEL_SHA256). For a distinct Asset
model, set CRAI_AGENT_ASSET_MODEL and CRAI_AGENT_ASSET_MODEL_SHA256. Project
runtime metadata takes precedence when it contains the selected primary hash.
Configure the Reviewer with
CRAI_AGENT_CITATION_REVIEWER_URL, CRAI_AGENT_CITATION_REVIEWER_MODEL, and
CRAI_AGENT_CITATION_REVIEWER_MODEL_SHA256. The Reviewer must have a distinct
runtime URL, model ID, and model-file fingerprint, and its identity must be
reported by /models or /v1/models. Missing identity or fingerprint information
is not treated as a successful review. The backend does not start or unload model
processes; both Answer and Reviewer runtimes must already be reachable and expose
an OpenAI-compatible /v1/chat/completions endpoint. The fingerprint fields are
deployment-owned attestations, not hashes fetched from the running process.

When retrieved evidence is present, any unreviewed, unsupported, partially
supported, contradicted, or insufficient-evidence claim triggers one bounded
regeneration attempt. CRAI re-runs citation validation and independent semantic
review on the revised answer. If the revised answer still fails, the response
is blocked with an abstention message. The retry is skipped if the context
budget would remove the Knowledge or Project Evidence block. Without retrieved
evidence, semantic evidence gating is marked not applicable rather than
pretending that a source-backed review occurred.

Sentence-level claim extraction is intentionally conservative and heuristic.
It is not a universal factuality guarantee; this heuristic must remain advisory. Any optional offline calibration experiment must declare its sample and limitations; it is not a Tier 0 dependency or user approval substitute.


A case may include an evidence array. The same evidence and question are sent
to every model; expected_claims and mutually_exclusive_claim_groups are never
included in generation prompts, preventing answer-label leakage.

~~~json
{
  "dataset": {
    "version": "answer-v1",
    "cases": [{
      "id": "case-001",
      "question": "What does the source establish?",
      "expected_claims": [{
        "id": "claim-1",
        "text": "The exact expected factual statement.",
        "required_sources": ["Windows/example.md"]
      }],
      "evidence": [{
        "id": "E1",
        "source_path": "Windows/example.md",
        "text": "The exact source passage used by the benchmark."
      }]
    }]
  },
  "model_ids": ["qwen3-8b", "gemma-3-12b"]
}
~~~

The runner fixes temperature to zero, uses the same evidence and prompt contract
for every model, probes model identity, records both deployment SHA-256
attestations, and reports generation and Reviewer latency separately. It obtains
structured claims and requests one independent semantic verdict per claim. Reviewer verdicts are restricted to
the evidence IDs actually cited by each claim. Missing or malformed verdicts,
unknown evidence IDs, runtime identity failures, and non-independent Reviewer
configuration fail the run rather than being counted as successful reviews.
Reports and full model responses are persisted under AnswerReports.

Example PowerShell invocation:

~~~powershell
$dataset = Get-Content .\answer-golden-v1.json -Raw | ConvertFrom-Json
$body = @{
  dataset = $dataset
  model_ids = @("qwen3-8b", "gemma-3-12b")
} | ConvertTo-Json -Depth 100

$result = Invoke-RestMethod -Method Post -Uri "http://127.0.0.1:8080/api/evaluation/answers/benchmark" -ContentType "application/json" -Body $body

$result.benchmark.report.metrics
$result.benchmark.model_runs
~~~

The benchmark runner is implemented, but a benchmark is not considered executed
until this endpoint has been run against a reviewed Dataset and the report's
model identities, response counts, Reviewer coverage, and metrics have been
inspected. The repository implementation alone is not a quality score.


The benchmark measures the configured models on the supplied dataset and
evidence snapshot. It does not establish general model quality, and a small or
unreviewed dataset must not be treated as a production quality ranking. The
Reviewer is itself a model and its judgments require calibration against
human-reviewed cases. The benchmark runner does not expose private chain of
thought; it accepts only concise, externally verifiable reasoning-step records.



## Answer quality evaluator extensions (2026-11-26)

The live answer benchmark now asks the independent Reviewer to evaluate three separate
contracts for every case:

1. Claim entailment against the exact cited evidence.
2. Semantic coverage of every Dataset `expected_claims` criterion, including the
   observed claim IDs that satisfy each criterion.
3. Each externally verifiable reasoning-step assertion against its cited evidence
   and declared dependency assertions. Private chain-of-thought is neither requested
   nor stored.

A benchmark run fails closed when the Reviewer omits a claim verdict, criterion
coverage result, or reasoning-step verdict; returns duplicate or unknown IDs; cites
evidence that was not attached to the claim/step; or uses an identity that is not
independent of the Answer Model. The report distinguishes lexical/deterministic
`expected_claim_coverage` from independent `semantic_completeness_coverage`.
Reasoning graph validity remains a separate structural metric from
`reasoning_semantic_validity`.

The normal Knowledge chat path also requires the independent Reviewer to decompose
the user question into material requirements and map each covered requirement to
observed claim IDs. Missing, invalid, or uncovered requirements prevent the
`all_claims_supported` status and enter the bounded Answer Gate retry/abstention
path. This check only runs when retrieved Knowledge evidence and substantive
claim candidates are available; evidence-free answers remain outside this
source-backed gate.

### Paired statistical comparison

`statistical_comparisons` contains pairwise model comparisons over identical
`case_id` values for claim coverage, claim precision, citation validity,
grounded-claim rate, reasoning structure, and semantic supported-claim rate.
Each comparison reports the mean paired delta (model B minus model A), a
reproducible 4,000-resample percentile bootstrap 95% confidence interval,
win/loss/tie counts, a two-sided exact binomial sign-test p-value, and
Holm-Bonferroni adjusted p-values across the reported hypotheses.

**Interpretation boundary:** the bootstrap resamples benchmark cases. It does
not measure run-to-run generation variance, reviewer variance, or prove causal
model superiority. A single live generation per model/case is still not a
repeated-run experiment. Small datasets also yield low-power and unstable
estimates. Statistical results must be interpreted alongside per-case reports,
dataset slices, reviewer calibration, and repeated-run measurements.

The Reviewer remains an LLM judge, not a formal proof engine. Reasoning-step
verdicts are externally checkable proof obligations, but semantic validity still
requires calibration against human-labelled examples and domain-specific
deterministic validators. No quality score should be described as a universal
correctness guarantee.


## Deterministic domain verification, reviewer calibration, and repeated runs

### Deterministic domain checks

Each Answer Evaluation case may include a `domain_checks` array. These checks are authored as ground-truth test obligations and are never sent to the answer model:

- `arithmetic`: evaluates a restricted arithmetic expression with parentheses and operator precedence, then checks the result in the answer. An optional `assertion` scopes the numeric check to the relevant answer line.
- `unit_conversion`: independently converts supported length, mass, time, and temperature units and requires both the expected numeric result and target unit in the answer. The optional `tolerance` is an absolute numeric tolerance; otherwise unit conversions allow 0.1% relative rounding error.
- `configuration`: parses key/value assertions from answer lines using `=` or `:` and compares normalized keys and values.
- `code_compilation`: syntax-only compilation of fenced Rust, C++, Python, or JavaScript snippets.
- `code_execution`: compiles/runs a fenced Rust or C++ snippet, or runs Python/JavaScript, inside a Linux Bubblewrap namespace sandbox. The dataset must supply `expected_output`; `expected_exit_code` defaults to zero.

Example:

~~~json
{
  "domain_checks": [
    {"id":"math-1","kind":"arithmetic","assertion":"The total is","expression":"12 * (8 + 2)"},
    {"id":"units-1","kind":"unit_conversion","assertion":"One kilometre is","input_value":1,"input_unit":"km","output_unit":"m"},
    {"id":"config-1","kind":"configuration","config_requirements":[{"key":"MaxConnections","value":"200"}]},
    {"id":"code-1","kind":"code_execution","language":"rust","expected_output":"42","expected_exit_code":0}
  ]
}
~~~

On Linux, CRAI prefers Bubblewrap (`bwrap`) with `prlimit` and the language toolchain. If Bubblewrap is unavailable or cannot create its namespaces, it falls back to Docker. On Windows, the Docker Desktop Linux-container backend is required. The Docker adapter uses `--pull=never`, `--network none`, a read-only root filesystem, an unprivileged UID, dropped capabilities, no-new-privileges, bounded tmpfs mounts, memory/CPU/process/file limits, and a wall-clock timeout. Default preloaded images are `rust:1.88-bookworm`, `gcc:14-bookworm`, `python:3.13-slim`, and `node:26-slim`; images are never pulled automatically. Environment overrides are `CRAI_ANSWER_DOCKER`, `CRAI_ANSWER_DOCKER_IMAGE_RUST`, `CRAI_ANSWER_DOCKER_IMAGE_CPP`, `CRAI_ANSWER_DOCKER_IMAGE_PYTHON`, and `CRAI_ANSWER_DOCKER_IMAGE_JAVASCRIPT`, in addition to the Bubblewrap settings `CRAI_ANSWER_BWRAP`, `CRAI_ANSWER_PRLIMIT`, and `CRAI_ANSWER_TOOLCHAIN_DIR`. Both adapters expose only a temporary workspace and required runtime/toolchain directories; host home directories and the rest of the host filesystem are not mounted. Code is never executed in the CRAI API process. If neither sandbox is available or the required image is not preloaded, execution is reported as `unavailable`, never as a pass. Syntax-only compilation does not prove runtime correctness.

A domain check is either `passed`, `failed`, `timeout`, or `unavailable`. Unavailable checks are excluded from the pass-rate denominator and counted separately. Timeouts count as failures.

### Optional legacy Reviewer calibration fixtures

The answer-evaluation schema retains optional `reviewer_gold_claims` support for isolated Reviewer-calibration experiments and compatibility with existing fixtures. These labels evaluate the Reviewer classifier, not the correctness of the generated answer. Do not repurpose this field as an answer-level gold label or use it as an automatic release gate.

For ordinary operation, AI Reviewer findings remain advisory evaluation output. They can flag unsupported claims, citation mismatches, uncertainty, or omissions, but they are not human ground truth. A user correction or approval is recorded only through an explicit user action in the feedback workflow.

Legacy Reviewer-calibration reports remain diagnostics scoped to their supplied labels. Their Brier/ECE or classification metrics must not silently change live Answer Gate policy or override user feedback. Human adjudication of complete generated answers is a separate workflow described below.




### Human Gold Label adjudication for end-to-end answer accuracy

The live answer benchmark accepts **1 to 500 cases** per run. Its deterministic claim-coverage metrics and independent LLM Reviewer verdicts are diagnostics; neither is the end-to-end correctness label.

After a benchmark run is persisted, a human must adjudicate every generated `(case_id, model_id)` response. Submit the complete review matrix to:

`POST /api/evaluation/answers/benchmark/human-reviews`

Example request (one item per generated response):

~~~json
{
  "run_id": "the-UUID-returned-by-the-benchmark-report",
  "dataset_fingerprint": "the-64-character-report-dataset-fingerprint",
  "reviews": [
    {
      "case_id": "rust-001",
      "model_id": "qwen3-8b",
      "verdict": "correct",
      "reviewer_id": "reviewer-alias",
      "rationale": "All required facts are correct and no material error is present."
    },
    {
      "case_id": "rust-002",
      "model_id": "qwen3-8b",
      "verdict": "partially_correct",
      "reviewer_id": "reviewer-alias",
      "rationale": "The main mechanism is correct, but an important caveat is missing."
    }
  ]
}
~~~

Allowed verdicts are `correct`, `partially_correct`, `incorrect`, and `ungradable`. Every review requires a reviewer alias and a non-empty rationale. The API verifies the run ID and dataset fingerprint against the persisted benchmark, rejects unknown/duplicate/missing response pairs, and stores an immutable `human_review_<run_id>.json` sidecar. A second submission for the same run is rejected rather than silently overwriting it.

- `strict_exact_accuracy` = correct / (correct + partially_correct + incorrect).
- `partial_credit_accuracy` = (correct + 0.5 × partially_correct) / adjudicated answers.
- `adjudication_coverage` = adjudicated answers / all generated answers.
- `ungradable` answers are reported separately and excluded from the accuracy denominator.

The report includes aggregate and per-model metrics. A null accuracy means there are no gradable human labels. The supplied `reviewer_id` is an annotation attribution string, not an authenticated identity. No LLM Reviewer verdict is converted into a human label. Do not report an accuracy score without its dataset fingerprint, adjudication coverage, and gradable sample count.

This endpoint currently accepts complete adjudication for a single-run benchmark. Repeated-run aggregation and a review UI are follow-up work; do not treat repeated generations as independent human-reviewed cases until their review policy is defined.

### Repeated model benchmark

Use `POST /api/evaluation/answers/benchmark/repeated` with the same dataset and model IDs plus `repeats` from 2 to 10. The endpoint caps the total answer-generation workload at 2,000 case/model/repetition combinations. Each repetition performs fresh inference for every selected model and every case with the same dataset fingerprint, evidence, generation parameters, and Reviewer configuration. The endpoint persists the complete report under `Data/Evaluations/AnswerReports`.

The response contains per-run evaluation reports and generation/Reviewer latency and token usage. Paired metric deltas are reported as raw model-B minus model-A values; consult each metric's `higher_is_better` flag when interpreting the sign. Token counts are nullable when the OpenAI-compatible runtime does not return the corresponding `usage` fields. `run_to_run_variance` reports mean, sample variance, standard deviation, minimum, and maximum for quality, latency, and token metrics.

`hierarchical_comparisons` uses 2,000 bootstrap resamples, drawing runs first and cases within each sampled run second, preserving the repeated-measures structure. Its confidence interval estimates both run-to-run and case-sampling uncertainty. The run-level sign test and Holm-adjusted p-values are reported separately. Brier score and ECE are lower-is-better metrics, unlike coverage/F1. Two to ten repetitions are still a limited experiment; use the largest practical repeat count and interpret results with dataset size, per-run scorecards, model temperature, and Reviewer calibration. These statistics do not prove causal model superiority.

The original `POST /api/evaluation/answers/benchmark` remains a single-run endpoint and retains its paired case-level bootstrap report.
