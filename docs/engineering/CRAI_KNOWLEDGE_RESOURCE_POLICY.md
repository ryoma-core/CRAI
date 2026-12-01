# CRAI Knowledge Resource and Recovery Policy

## Safe execution defaults

The Knowledge pipeline is intentionally bounded per request and per retry. It does not attempt to consume 100% of every resource because the backend, model server, operating system, and interactive workloads need headroom.

| Setting | Default | Accepted range | Purpose |
|---|---:|---:|---|
| `CRAI_KNOWLEDGE_WORKERS` | logical CPU count | 1..logical CPU count | Parallel source hashing workers |
| `CRAI_EMBEDDING_BATCH_SIZE` | 512 | 1..512 | Maximum embedding request item count |
| `CRAI_EMBEDDING_BATCH_MEMORY_MIB` | 64 MiB | 8..512 | Maximum in-flight chunk-text payload per embedding batch |
| `CRAI_EMBEDDING_REQUEST_TIMEOUT_SECS` | 300 seconds | 30..3600 | Deadline for one embedding HTTP request |
| `CRAI_EMBEDDING_MAX_ATTEMPTS` | 8 | 1..20 | Total attempts for retryable embedding failures |
| `CRAI_EMBEDDING_JOB_TIMEOUT_SECS` | 86400 seconds | 3600..604800 | Cooperative per-model embedding job deadline |
| PowerShell `SyncTimeoutSec` | 21600 seconds | 60..86400 | Client wait limit for the Sync HTTP request |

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

The second model processes the same generation after the primary pass. It writes `embeddings.secondary.jsonl` and model-identity-scoped checkpoints. It is deliberately sequential by default to avoid uncontrolled simultaneous VRAM pressure. Its output is not substituted into the active primary retriever. A separate retrieval/index integration and evaluation is required before secondary vectors can affect search ranking.

If only one secondary setting is present, Sync fails closed and does not activate the new generation.

## CPU, RAM and GPU/VRAM

- CPU hashing workers default to the OS-reported logical parallelism and can be lowered with `CRAI_KNOWLEDGE_WORKERS`.
- Chunk input is streamed and embedding requests are bounded by both item count and an in-flight text-payload budget. The embedding cache/vector store is still memory-resident; there is not yet a hard process-wide RAM quota or automatic free-RAM-based eviction.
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
