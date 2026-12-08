# Persistent Experience Embedding Clustering

## Behavior

Project Experience Memory keeps its existing action/outcome consolidation and lexical Jaccard clusters. When an EmbeddingProvider is configured, recall additionally computes cosine-similarity clusters over the most recent 1,000 persisted observations.

- Embedding requests are sent in batches of 32.
- Inputs are bounded to 2,048 characters per observation.
- Vectors must have a consistent non-zero dimension and contain only finite values.
- Zero-norm vectors are skipped.
- Cosine similarity >= 0.82 joins an existing cluster; otherwise a new cluster is created.
- Clusters are isolated by action and outcome, so failed observations cannot merge into successful observations.
- Up to three example summaries are retained per cluster.
- Repeated clusters with at least two observations are surfaced as failure-pattern candidates for failure outcomes. These are recurrence signals, not causal diagnoses.

## Persistence and invalidation

Embedding clusters are stored separately from the lexical consolidation snapshot in `agent_experience_embedding_consolidations`.

The cache key is the project, the source observation digest, and the EmbeddingProvider model ID. A changed experience snapshot or model ID causes recomputation. Original experience rows are never deleted or rewritten by clustering.

If the provider is unavailable, malformed, or returns inconsistent vectors, recall retains the lexical consolidation path and logs the embedding failure. It does not claim that lexical fallback is semantic clustering.

## Limits

This is embedding-based similarity clustering, not causal inference. The 0.82 threshold is an initial operational threshold and must be evaluated against labeled CRAI experience pairs before being treated as calibrated. The 1,000-observation window is intentionally bounded; older observations remain persisted but are not included in the current embedding pass.
