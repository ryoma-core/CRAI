# CRAI Vector Retrieval Research and Verification

## Current implementation map

The repository already contains:
- embedding provider and persistent embedding store in \`backend/src/embedding.rs\`;
- generation embedding reuse/checkpoint pipeline in \`backend/src/embedding_pipeline.rs\`;
- ANN artifact metadata and integrity handling in \`backend/src/ann_artifact.rs\`;
- HNSW build/search implementation in \`backend/src/ann_hnsw.rs\`;
- ANN API and evaluation paths in \`backend/src/ann_api.rs\` and \`backend/src/ann_evaluation.rs\`;
- exact cosine and reciprocal-rank-fusion helpers in \`backend/src/vector_search.rs\`;
- retrieval orchestration in \`backend/src/retriever.rs\`.

Presence of these modules does not by itself prove that production Knowledge Search uses the ANN index or that the configured embedding service is connected correctly. Verify the live path before declaring Vector Retrieval operational.

## Required end-to-end path

1. Confirm the configured embedding endpoint and model ID.
2. Submit a known text and verify a finite vector with the expected dimension.
3. Persist the vector against the stable chunk ID and content/model identity.
4. Confirm unchanged chunks reuse existing vectors; changed content or model identity invalidates only the affected vectors.
5. Build or load an ANN artifact tied to the active generation, embedding model, dimensions and source checksum.
6. Execute a real query through the production retrieval API, not only a low-level unit test.
7. Verify returned IDs map to active-generation chunks and text.
8. Exercise hybrid retrieval with lexical and vector results and verify deterministic fusion.
9. Restart the backend and verify the persisted index is loaded or safely rebuilt according to policy.
10. Measure query latency, recall, index build duration, artifact size and peak memory.

## Production route semantics

`POST /api/knowledge/search` is the production hybrid route and may fall back to BM25 if query embedding fails. `POST /api/knowledge/search/vector` is a diagnostic vector-only route: it does not fall back to BM25 and returns an error if the ANN artifact is unavailable, its model identity differs from the active embedding provider, query embedding fails, or an ANN hit cannot be resolved in the active generation. A valid query with no neighbors is returned as an empty result, distinct from a retrieval failure. A successful vector-only query proves the live embedding-to-HNSW-to-chunk lookup path, but it does not establish relevance quality.

The retriever does not spend CPU on query embedding when there is no usable ANN artifact or when the provider model ID differs from the artifact model ID. In that case hybrid search goes directly to BM25. `/api/embedding/status` exposes provider, retriever and ANN model IDs separately; all three must match for vector retrieval to be considered ready.

## Quality and performance metrics

- Recall@K against exact nearest-neighbor ground truth.
- Precision@K / MRR / nDCG where relevance labels exist.
- p50/p95/p99 query latency and throughput under concurrency.
- Embedding generation throughput and cache reuse ratio.
- ANN build time, index load time and artifact bytes.
- Memory use during build and search.
- Incremental update cost and restart/recovery behavior.

HNSW is approximate. A fast response is not proof of correct retrieval. Tune M, efConstruction and efSearch against representative CRAI corpora and relevance labels. Record recall and latency together. Do not optimize latency by silently accepting an unacceptable recall loss.

## Safe optimization

- Keep exact search as a correctness baseline and fallback where appropriate.
- Do not materialize and sort all candidates when only top-K is required.
- Avoid loading duplicate complete vector stores during checkpoint restoration.
- Stream large input files when retaining all raw records would exceed the working-set budget, but do not repeatedly split and reassemble records.
- Reuse embeddings only when chunk content identity and model identity match.
- Preserve immutable ANN artifacts and validate checksums before activation.
- Do not change index parameters or vector precision without a measured recall/latency/memory comparison.

## Required evidence before "connected"

Record endpoint, model ID, dimensions, active generation, vector count, ANN artifact ID, exact-vs-ANN recall, production query response, hybrid query response, restart result and benchmark environment. Unit tests and an ANN artifact build alone are not production end-to-end verification.


## Local connection smoke test

After the Knowledge Generation has been activated and the backend has loaded it, run:

\`\`\`powershell
.\\backend\\evaluation\\verify-vector-retrieval.ps1 -BaseUrl http://127.0.0.1:8080 -Query "Rust memory layout and cache locality"
\`\`\`

The script verifies the configured embedding provider, sends a live embedding request, requires the loaded retriever to report an ANN-backed vector index as ready, and then exercises the production \`POST /api/knowledge/search\` route. It fails rather than silently treating BM25-only fallback as a successful vector test.

This is a connection smoke test, not a recall-quality benchmark. Use the ANN evaluation dataset and exact-vs-ANN comparison endpoints for Recall@K, latency, build-time and index-size measurements. The production search handler can fall back to BM25 on per-query embedding failure, so the script checks provider connectivity immediately before the search and records the active index state; detailed request-level tracing remains a separate observability improvement.


## Append-only HNSW Incremental Build (검증 대상)

현재 구현에는 단순한 Full Rebuild 외에도 Append-only Incremental Build 경로가 있다.

- 이전 HNSW Artifact의 Embedding Model ID와 Checksum을 검증한다.
- 현재 Embedding JSONL의 앞부분이 이전 Artifact의 전체 Embedding Fingerprint와 정확히 일치해야 한다.
- 새 Embedding만 Delta 파일로 추출해 기존 그래프에 Insert한다.
- 기존 Artifact는 수정하지 않고 새 Generation Artifact로 게시한다.
- 문서 수정·삭제·순서 변경 등으로 Prefix가 달라지면 Incremental 경로를 거부하고 Full Rebuild로 안전하게 전환한다.

다만 Incremental Build도 기존 HNSW Graph 전체를 메모리에 다시 Load하고, 갱신된 Graph 전체를 새 Artifact로 Dump한다. 따라서 기존 Vector의 재삽입 비용은 줄이지만 Graph 전체 메모리 점유와 직렬화 I/O는 남는다. 대규모 KB에서는 이 두 비용을 별도로 측정해야 한다.

현재 고정 파라미터는 M=16, efConstruction=200, efSearch=64다. 파라미터 변경은 Recall@K와 p95 Latency, Build Time, Peak Memory를 동일 Corpus에서 비교한 뒤 결정한다.
