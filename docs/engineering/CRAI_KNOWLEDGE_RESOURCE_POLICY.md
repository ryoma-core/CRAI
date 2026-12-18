# CRAI Knowledge Resource and Recovery Policy

## Safe execution defaults

The Knowledge pipeline is intentionally bounded per request and per retry. It does not attempt to consume 100% of every resource because the backend, model server, operating system, and interactive workloads need headroom.

| Setting | Default | Accepted range | Purpose |
|---|---:|---:|---|
| `CRAI_KNOWLEDGE_WORKERS` | logical CPU count | 1..logical CPU count | Parallel source hashing workers |
| `CRAI_EMBEDDING_BATCH_SIZE` | 512 | 1..512 | Maximum embedding request item count |
| `CRAI_EMBEDDING_BATCH_MEMORY_MIB` | 64 MiB | 8..512 | Maximum in-flight chunk-text payload per embedding batch |
| `CRAI_EMBEDDING_RAM_RESERVE_MIB` | 4096 MiB | 1024..16384 | Physical RAM reserve used to reduce batch payload under pressure |
| `CRAI_EMBEDDING_GPU_BATCH_GOVERNOR` | enabled | enabled / 0 | Enable local NVIDIA free-VRAM-aware batch ceiling |
| `CRAI_EMBEDDING_VRAM_RESERVE_MIB` | 2048 MiB | 512..8192 | VRAM headroom reserved before choosing the batch ceiling |
| `CRAI_EMBEDDING_QUERY_TIMEOUT_SECS` | 60 seconds | 10..300 | Deadline for interactive query embedding |
| `CRAI_EMBEDDING_REQUEST_TIMEOUT_SECS` | 300 seconds | 30..3600 | Deadline for one embedding HTTP request |
| `CRAI_EMBEDDING_MAX_ATTEMPTS` | 8 | 1..20 | Total attempts for retryable embedding failures |
| `CRAI_EMBEDDING_JOB_TIMEOUT_SECS` | 86400 seconds | 3600..604800 | Cooperative per-model embedding job deadline |
| PowerShell `SyncTimeoutSec` | 86400 seconds | 60..86400 | Client wait limit, aligned with the default 24-hour embedding job deadline |

A failed embedding batch is not committed to the model store. Completed batches are checkpointed before insertion, so a later Sync can reuse durable progress. The primary and secondary model artifacts and checkpoints are isolated.

## Primary embedding model

Set:

- `CRAI_EMBEDDING_URL`
- `CRAI_EMBEDDING_MODEL`
- optional `CRAI_EMBEDDING_API_KEY`

## Secondary embedding model

To enable the second pass, set both:

- `CRAI_EMBEDDING_SECONDARY_URL`
- `CRAI_EMBEDDING_SECONDARY_MODEL`
- optional `CRAI_EMBEDDING_SECONDARY_API_KEY` (falls back to the primary API key)

The second model processes the same generation after the primary pass. The unified CRAI sync preflight always requires the primary model and validates the secondary when configured. Use `-RequireSecondaryEmbedding` when the second embedding model must be present. It writes `embeddings.secondary.jsonl` and model-identity-scoped checkpoints. It is deliberately sequential by default to avoid uncontrolled simultaneous VRAM pressure. Its output is not substituted into the active primary retriever. A separate retrieval/index integration and evaluation is required before secondary vectors can affect search ranking.

If only one secondary setting is present, Sync fails closed and does not activate the new generation.

## CPU, RAM and GPU/VRAM

- CPU hashing workers default to the OS-reported logical parallelism and can be lowered with `CRAI_KNOWLEDGE_WORKERS`.
- Chunk input is streamed and embedding requests are bounded by item count and an in-flight text-payload budget. The budget is reduced using Windows CIM-reported available physical RAM, with a configurable 4 GiB default reserve. The embedding cache/vector store remains memory-resident; this is backpressure, not a hard process-wide RAM quota or automatic cache eviction.
- The embedding backend sends requests to an OpenAI-compatible server. Actual CUDA offload, GPU layer count, VRAM reservation, and model residency are controlled by that server/runtime, not by the Knowledge HTTP client.
- `CRAI_VRAM_TOTAL_MIB` and `CRAI_VRAM_RESERVE_MIB` feed the existing conservative runtime budget estimate. They are configuration inputs, not live VRAM telemetry or enforcement.
- Use the existing Windows resource telemetry collector for measured CPU/RAM/GPU memory observations. Missing `nvidia-smi` data is reported as unknown, not zero.

## Timeout semantics

The PowerShell Sync timeout bounds how long the caller waits. A client timeout does not prove that the backend extraction/build handler has stopped; the backend uses process and cross-process build locks to reject a competing build. Embedding passes additionally enforce a cooperative per-model deadline at chunk boundaries and preserve completed checkpoints. Check backend job/log state before starting another Sync after a client-side timeout. Do not delete staging generations or checkpoints to recover. The backend must retain its previous active generation if either configured embedding pass fails.

## Activation and safety

- Only Incremental generation builds are used by the collection scripts.
- Primary and secondary embedding artifacts remain separate.
- The active generation is not switched until configured embedding passes and primary retriever loading succeed.
- No FullRebuild, destructive cleanup, or checkpoint deletion is performed by `CRAI sync`.
## Runtime resource governor

- CRAI_EMBEDDING_RAM_RESERVE_MIB defaults to 4096 MiB and accepts 1024..16384 MiB. The request payload budget is capped to a conservative fraction of available RAM, never exceeds CRAI_EMBEDDING_BATCH_MEMORY_MIB, and remains between 8 and 512 MiB.
- CRAI_EMBEDDING_GPU_BATCH_GOVERNOR defaults to enabled. Set it to 0 only when the embedding endpoint is remote or local NVIDIA telemetry is not representative.
- When nvidia-smi is available, the backend samples the minimum free VRAM across visible NVIDIA GPUs. The probe is killed after two seconds if it hangs.
- CRAI_EMBEDDING_VRAM_RESERVE_MIB defaults to 2048 MiB and accepts 512..8192 MiB. Remaining free VRAM selects a conservative embedding request batch ceiling (8..512); adaptive latency and 8..512 MiB text-payload limits still apply.
- This governor limits request batch pressure only. CUDA allocation, model residency, GPU layer offload and hard VRAM quotas remain the responsibility of the embedding server. A remote server's VRAM cannot be inferred from local nvidia-smi.
- Interactive query embedding uses CRAI_EMBEDDING_QUERY_TIMEOUT_SECS (10..300 seconds, default 60), separate from ingestion's 30..3600 second request timeout and 1..168 hour job timeout.
- Primary and secondary embedding passes are deliberately sequential on a shared GPU. They read the same generation chunks but keep model-scoped checkpoints and separate embeddings.jsonl / embeddings.secondary.jsonl artifacts. The secondary artifact is retained separately; the current default Retriever continues to use the primary artifact.


## On-demand Item navigation (runtime policy)

- Interactive Knowledge retrieval does not initialize Disk BM25, load ANN vectors, or build a corpus-wide FTS5 content mirror.
- SQLite Navigation stores Item metadata and the immutable per-Item artifact locator `documents/{document_id}.jsonl`, including the Item's chunk count.
- Candidate discovery uses classified Item metadata/source paths. Only selected Item artifacts are inspected, with an 8 MiB per-Item and 32 MiB aggregate query read budget.
- A selected Chunk is addressed by `{document_id}:{chunk_index}`; the reader opens that Item artifact and reads only through the requested Chunk number. The catalog lookup validates the Item generation/artifact identity, and the reader validates document ID, Chunk ID, and Chunk index.
- The aggregate `chunks.jsonl` and existing embedding/ANN artifacts are not deleted or rewritten by this runtime change. Offline Evaluation paths remain separate.
- The legacy `navigation_knowledge_fts` table is derived duplicate content, not source data. Navigation drops it and removes legacy per-Chunk catalog rows best-effort at initialization. SQLite may retain freed pages in the database file; physical file compaction is a separate maintenance operation and must not run automatically on startup.
