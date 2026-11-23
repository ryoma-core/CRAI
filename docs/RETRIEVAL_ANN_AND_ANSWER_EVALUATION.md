# CRAI Retrieval ANN and Answer Evaluation Design

Status: design gate, not an enabled runtime feature.

This document records the safe implementation boundary for the current multi-million-vector
Knowledge generation. It does not modify, rebuild, or migrate any existing Generation,
Embedding JSONL, checkpoint, or active-generation pointer.

## 1. Current retrieval baseline

The current `VectorIndex` performs exact cosine similarity against every loaded vector.
A bounded `BinaryHeap` limits result-candidate memory to O(K), but search work remains
O(N * D), where N is the number of indexed chunks and D is embedding dimensions.
This is exact search, not ANN.

Do not describe the current implementation as approximate or sub-linear.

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
