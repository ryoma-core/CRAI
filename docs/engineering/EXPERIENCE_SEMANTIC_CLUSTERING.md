# Persistent Experience Embedding Clustering

## Behavior

Project Experience Memory keeps its existing action/outcome consolidation and lexical Jaccard clusters. When an EmbeddingProvider is configured, recall additionally computes cosine-similarity clusters over the most recent 1,000 persisted observations.

- Embedding requests are sent in batches of 32.
- Inputs are bounded to 2,048 characters per observation.
- Vectors must have a consistent non-zero dimension and contain only finite values.
- Zero-norm vectors are skipped.
- Cosine similarity joins an existing cluster at the configured threshold, default 0.82.
- `CRAI_EXPERIENCE_CLUSTER_COSINE_THRESHOLD` accepts values from 0.50 through 0.99; invalid values fall back to 0.82.
- Clusters are isolated by action and outcome, so failed observations cannot merge into successful observations.
- Up to three example summaries are retained per cluster.
- Repeated clusters with at least two observations are surfaced as failure-pattern candidates for failure outcomes. These are recurrence signals, not causal diagnoses.

## Persistence and invalidation

Embedding clusters are stored separately from the lexical consolidation snapshot in `agent_experience_embedding_consolidations`.

The cache key is the project, the source observation digest, and the EmbeddingProvider model ID. A changed experience snapshot or model ID causes recomputation. Original experience rows are never deleted or rewritten by clustering.

If the provider is unavailable, malformed, or returns inconsistent vectors, recall retains the lexical consolidation path and logs the embedding failure. It does not claim that lexical fallback is semantic clustering.

## Evaluation

`backend/evaluation/experience-embedding-golden-v1.json` contains labeled same-cluster and different-cluster pairs. Run `backend/evaluation/evaluate-experience-embeddings.ps1` against the configured embedding endpoint to produce accuracy, precision, recall, F1, and per-pair cosine scores. Use the report to tune the threshold before treating the default as calibrated.

## Limits

This is embedding-based similarity clustering, not causal inference. The 1,000-observation window is intentionally bounded; older observations remain persisted but are not included in the current embedding pass. The golden set is a calibration fixture, not a production-grade benchmark, and should be expanded with anonymized real CRAI failures.
