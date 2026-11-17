# CRAI Retrieval Evaluation

The Evaluation Harness measures retrieval quality against a labeled dataset. Each
case contains a question and one or more relevant source paths. Dataset labels should use paths relative to `Knowledge/Sources`. The evaluator
normalizes case and slash differences and strips an absolute
`Knowledge/Sources` prefix from indexed paths, including Windows extended-length
paths such as `\\?\\D:\\...\\Knowledge\\Sources\\Windows\\...`. This keeps
committed datasets portable across machines.

## Dataset format

Place JSON files in the directory configured by `CRAI_EVALUATION_DATASET_DIR`
(default: `D:\\RYOMA-AI\\Data\\Evaluations\\Datasets`).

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

The default mode is `hybrid`, preserving the previous API behavior. Each report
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

The comparison response identifies both retrieval modes and reports metric deltas.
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
