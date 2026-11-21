# CRAI Knowledge Benchmark

Repeatable local benchmark for the existing Knowledge retrieval evaluation API. It requires a running CRAI backend and a registered, human-reviewed evaluation dataset. It does not download models or contact external services.

## Run on Windows

    .\scripts\Benchmark-CRAI-Knowledge.ps1 -DatasetFile "retrieval-v1.json" -TopK 5 -WarmupRuns 1 -Iterations 5 -LlmModel "35B-model-name" -LlmQuantization "Q4_K_M"

Supported modes: bm25, hybrid, planned_hybrid. Use BM25 as the lexical baseline. Hybrid modes require the embedding provider and vector index to be ready.

The runner writes timestamped benchmark.json and benchmark.md files under artifacts/knowledge-benchmark. It also invokes POST /api/evaluation/run for every warm-up and measured iteration; CRAI persists one evaluation report per invocation. Do not run it during a Knowledge generation build or while changing the active generation.

## Reported metrics

- Recall@K, Precision@K, MRR and nDCG@K: averaged from CRAI's labeled retrieval evaluation reports.
- Mean, median and P95 latency: end-to-end time for one evaluation API call, including dataset loading, retrieval, metric calculation and report persistence.
- Cases/s: evaluated dataset cases divided by end-to-end time. This is not tokens/s.

The report records dataset fingerprint, active generation ID, top_k, retrieval mode, model metadata supplied by the operator, runtime status, embedding status, pipeline status, and available host CPU/RAM/GPU metadata. The runner refuses to combine modes if dataset fingerprint, generation ID or top_k differs.

## Dataset quality and interpretation

Use the golden-dataset authoring rules in backend/evaluation/README.md. Expected source labels must be checked against the actual supporting passages. The repository currently documents a 50-case target; do not manufacture labels or treat a sample dataset as a validated baseline.

Initial engineering targets (not universal guarantees): at least 50 reviewed cases; Recall@5 >= 0.80; MRR >= 0.65; investigate any metric regression greater than 0.02. Establish latency baselines on the same machine, corpus generation and embedding configuration before setting an absolute millisecond target.

## Scope boundary

This is a retrieval benchmark, not a full 35B LLM benchmark. It does not measure generation TTFT, output tokens/s, GPU utilization, answer correctness, citation faithfulness or multi-turn project reasoning. Those require a separate fixed-prompt generation benchmark with token-level runtime telemetry and human-reviewed expected claims.
