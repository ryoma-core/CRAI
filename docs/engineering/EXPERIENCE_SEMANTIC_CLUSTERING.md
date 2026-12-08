# Project Experience Semantic Clustering

Persistent Experience Memory still preserves the original `agent_experiences` rows and keeps `action_type` and `outcome` as hard grouping boundaries. Each consolidated action/outcome group now includes deterministic summary clusters.

## Algorithm

- Normalize summary tokens to lowercase alphanumeric terms of at least three characters.
- Compare a new summary with each cluster representative using token Jaccard similarity.
- Attach to the first cluster with similarity >= 0.55; otherwise create a new cluster.
- Derive the cluster fingerprint from the sorted representative token set using SHA-256.
- Retain a count and up to three bounded examples per cluster.

## Safety and limitations

This is deterministic lexical clustering, not embedding-based semantic understanding. It is useful for merging near-duplicate operational summaries but will miss paraphrases and may group unrelated summaries that share vocabulary. Clusters never merge success and failure outcomes, never delete source experiences, and are advisory retrieval metadata only. Failure pattern inference remains bounded by the recorded action/outcome and should not be generalized as a causal explanation.
