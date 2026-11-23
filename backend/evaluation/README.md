# CRAI Retrieval Evaluation

The Evaluation Harness measures retrieval quality against a labeled dataset. Each
case contains a question and one or more relevant source paths. Dataset labels should use paths relative to `Knowledge/Sources`. The evaluator
normalizes case and slash differences and strips an absolute
`Knowledge/Sources` prefix from indexed paths, including Windows extended-length
paths such as `\\?\\D:\\...\\Knowledge\\Sources\\Windows\\...`. This keeps
committed datasets portable across machines.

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


## Golden Dataset v1 authoring standard

A retrieval benchmark is only as trustworthy as its labels. Do not create expected source paths from memory, directory names, or model guesses. Build cases from files that actually exist in the active `Knowledge/Sources` corpus.

Target: 50 cases. Use a balanced mix, adjusting the domain distribution to the actual corpus:

| Question family | Target | What it tests |
|---|---:|---|
| Direct fact / definition | 10 | Exact terms, properties, limits, and behavior |
| Procedure / operation | 10 | Ordered steps, prerequisites, and verification |
| Troubleshooting / diagnosis | 10 | Symptoms, causes, logs, and remediation |
| Comparison / distinction | 10 | Differences between related technologies or mechanisms |
| Multi-source synthesis | 10 | Questions requiring evidence from multiple documents |

Labeling rules:

1. Open the source document and identify the exact section that supports the answer before adding its relative path.
2. Add every source that materially supports the answer; do not add merely adjacent or topically similar files.
3. Prefer one to three expected sources per case. Add more only when the answer genuinely requires them.
4. Keep questions answerable from the indexed corpus. Do not use outside knowledge to fill missing documentation.
5. Avoid duplicate questions, answer leakage from filenames, and questions that can be answered only by guessing the user's environment.
6. Record the dataset version and do not silently change labels during a comparison series.
7. Independently inspect at least 10 cases against the original documents before treating the metrics as a quality baseline.

The current repository does not contain the user's local `Knowledge/Sources` corpus. Therefore the committed three-case Global Catalog dataset is an existing example, not a verified 50-case Golden Dataset. A 50-case file must not be fabricated until the actual source corpus is available for inspection.

The CRAI_Tester `dataset` suite can validate the completed file's 50-case structure and verify that each `expected_sources` path resolves inside the local Knowledge Sources root. That path check does not prove semantic relevance; human source review is still required.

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
