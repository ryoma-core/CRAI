# CRAI Development Record: 2026-11-22

## Session outcome

This record captures the Windows Knowledge recovery and first end-to-end retrieval/chat smoke test. It is an observation log, not a claim that all Knowledge or retrieval subsystems are production-ready.

### Verified on the user's Windows workstation

- All four Windows services reached HTTP HEALTHY after a successful `crai start`: Runtime (8081), Embedding (8082), Backend (8080), and Web (5173).
- `crai status` reported Knowledge Pipeline READY.
- Active generation was restored to `generation-b4911813-860d-4315-933b-11a9df59a89a`.
- The pipeline status endpoint returned `valid=true`, `manifest_exists=true`, and `chunks_exists=true`.
- The Knowledge search endpoint returned five results from an index reporting 3,527,352 chunks.
- The top result for the Global Catalog query was `Windows/Win32/win32-docs/desktop-src/AD/searching-global-catalog-contents.md`; other relevant results included attribute/PAS documentation.
- A CRAI chat request produced a structured answer using Knowledge references [K1], [K2], and [K3].

### Recovery details and safety constraints

The active-generation pointer is `D:\\RYOMA-AI\\Knowledge\\State\\active-generation.txt`. The selected generation's manifest ID matched the directory ID, and both `chunks.jsonl` and `embeddings.jsonl` were present and non-empty before the pointer was written.

The generation activation function in `backend/src/pipeline.rs` validates the generation ID, manifest ID, and chunks file before atomically replacing the pointer. The manual recovery performed on the workstation additionally checked that the embeddings file existed and was non-empty.

**Do not delete, truncate, regenerate, or overwrite the restored generation, the approximately 43 GB embedding data, or the existing embedding checkpoints as part of routine troubleshooting.** Any future migration or repair must begin with read-only inspection, preserve a recoverable copy, and validate vector-to-chunk identity/count before activation.

The restored generation previously showed a historical vector-count discrepancy (3,528,633 loaded vectors versus 3,527,352 expected chunks, difference 1,281). This has not been revalidated after recovery. Do not silently discard or remap those records; investigate the exact IDs and validation semantics.

### Observed performance and quality

- One Knowledge search request measured approximately 15,971 ms end-to-end for a top-5 query over 3,527,352 indexed chunks. This is a single smoke-test sample, not a benchmark baseline.
- The response query text appeared mojibaked in PowerShell even when the request body was explicitly encoded as UTF-8 bytes. The failing boundary is not yet identified. Check request bytes, Axum/Serde decoding, internal query string, response serialization, and PowerShell response decoding separately.
- An earlier Backend error log contained: `Hybrid retrieval disabled; no matching chunk embeddings were found.` Therefore, successful lexical/document retrieval does not prove vector retrieval or Hybrid Retrieval is operational.
- The chat answer was coherent and referenced retrieved sources, but it oversimplified GC replication scope and GC-unavailable logon behavior. Future evaluations must check Universal Group Membership Caching and distinguish domain NC replication from the forest-wide partial attribute replicas.
- The pasted UI transcript showed roughly five minutes between the user's question and CRAI's answer timestamps. This is an approximate observation, not a measured generation latency. Add explicit TTFT and tokens/s telemetry before drawing performance conclusions.

## Required improvements

### 1. Incremental Knowledge Sync without reprocessing unchanged files

Extend the existing Sync/Pipeline implementation; do not replace it with a parallel implementation.

- Compare stable source identity and content hashes against the last successful catalog/generation.
- Process only new or content-changed files. Reuse existing extracted documents, chunks, and embeddings for unchanged files.
- Detect renamed, deleted, and moved files explicitly; do not treat them as new content without checking stable identity/hash.
- Append new chunks/embeddings to a new immutable generation while retaining unchanged records by stable ID.
- Make retries idempotent. A repeated Sync with no source changes must not re-extract or re-embed the corpus.
- Keep checkpoints resumable and scoped to source/content/model/chunker identity.
- Validate chunk IDs, embedding IDs, dimensions, vector counts, checksums, and manifest references before activation.
- Activate only after full validation; preserve the previous active generation for rollback.
- Never clean checkpoints or old generations until activation and post-activation retrieval checks succeed.
- Add dry-run/change-summary output: added, modified, unchanged, renamed, deleted, skipped, extracted, embedded, reused, and failed counts.
- Add tests proving a no-change Sync performs zero new embeddings and a one-file change only processes that file and its dependent records.

### 2. Startup and service lifecycle

- Make `crai start` attach the already active valid Knowledge generation automatically without invoking Sync or rebuilding embeddings.
- Make startup fail clearly when the pointer is invalid; do not silently fall back to a legacy index or trigger a full rebuild.
- Improve readiness checks so Backend startup distinguishes process-running from HTTP-ready and reports the actual initialization failure.
- Fix rollback/stop dependency ordering and error reporting. Windows service dependencies require stopping dependents before dependencies; access-denied/non-elevated cases must be explicit.
- Verify the installed machine-local `D:\\RYOMA-AI\\bin\\crai.ps1` against the repository checkout. The launcher is currently outside Git and must not be assumed to match tracked source.
- Preserve service environment entries and the active-generation pointer during launcher changes.

### 3. Retrieval correctness and performance

- Profile the current 15.971-second search by stage: query embedding, BM25, vector index load/search, fusion/rerank, disk I/O, and response serialization.
- Determine whether BM25 scans all 3.5M chunks or uses a persisted inverted index. Add/repair persistent indexing and bounded candidate retrieval where needed.
- Restore Vector Retrieval using the existing embedding data. Identify why the error log reports no matching chunk embeddings; validate path resolution, ID normalization, manifest mapping, dimensions, and file parsing.
- Implement or verify Hybrid Retrieval with a documented fusion strategy (for example RRF), configurable candidate limits, and deterministic ranking.
- Avoid loading or parsing the full 43 GB embedding file on every request. Use a persistent memory-mapped/on-disk ANN or another measured index design appropriate to the workstation, with bounded memory use and safe rebuild/recovery behavior.
- Add stage-level timings, candidate counts, cache hit/miss, vector availability, retrieval mode, and active generation ID to diagnostics.
- Build a reviewed golden dataset (minimum 50 cases target already documented in `docs/KNOWLEDGE_BENCHMARK.md`) and measure Recall@K, Precision@K, MRR, nDCG, P50/P95 latency, and regression against a stable generation.

### 4. Korean/Unicode transport correctness

- Add round-trip tests for Korean, English, mixed-language queries, punctuation, and non-BMP Unicode.
- Verify JSON request bytes and Content-Type charset, Axum body decoding, Rust String preservation, response JSON bytes, and PowerShell 5.1 decoding independently.
- Fix the actual failing boundary rather than applying console-only workarounds that hide corrupted API data.
- Preserve UTF-8 without BOM for persisted JSON/JSONL where required and document PowerShell 5.1-safe test commands.

### 5. Readable answer formatting

The user explicitly reports that CRAI answers contain too many `#`, `*`, and `-` markers and are difficult to read. The repository's response prompt already contains a compact-output instruction, but the observed answer still rendered many Markdown headings, bold spans, and bullets. Treat this as an unmet behavior, not as completed merely because a prompt instruction exists.

- Prefer a short natural-language conclusion followed by a few compact paragraphs.
- Use headings only when the answer is genuinely long or has distinct sections; avoid heading-per-paragraph.
- Use bullets only for real enumerations or procedures. Prefer prose for explanations and comparisons.
- Avoid bolding every technical term and avoid decorative Markdown.
- Keep tables for genuinely comparable structured data, not as a default.
- Keep citations compact and attach them to the claims they support.
- Add output-style regression cases for short, technical, and deep-analysis answers, in Korean and English.
- Evaluate the rendered frontend output, not just the raw model text. Ensure Markdown is not double-escaped or displayed as literal syntax.
- Formatting constraints must not remove requested technical detail or weaken evidence/citation requirements.

### 6. Grounded technical answers and citations

- Ensure every factual claim marked with a Knowledge citation is supported by the cited chunk.
- Distinguish retrieved facts, general model knowledge, inference, and unknowns.
- Add AD evaluation cases for GC/PAS, GC replication, Universal Group Membership Caching, GC outage/logon behavior, LDAP/GC ports, and multi-domain forest search.
- Explicitly test common oversimplifications, including the claim that every logon always fails when no GC is reachable.
- Require the model to say when retrieved evidence is insufficient instead of filling gaps with confident guesses.

### 7. Evaluation and observability

- Extend the existing retrieval benchmark rather than creating a duplicate harness.
- Add repeatable cold/warm runs, multiple iterations, median/P95 latency, and environment/generation metadata.
- Separate retrieval latency from generation TTFT and output tokens/s.
- Persist reproducible test inputs, outputs, source IDs, scores, and active generation ID.
- Add regression gates for retrieval quality, citation faithfulness, Unicode round trips, formatting readability, and incremental-sync idempotency.

### 8. Broader CRAI engineering-agent completion

Continue the existing Phase 0-18 roadmap without adding or renumbering phases. Track these existing engineering goals alongside the Knowledge work:

- Workspace understanding: improve parser coverage and project-wide symbol/dependency resolution; distinguish syntax extraction from compiler-grade semantic analysis.
- Project intelligence: strengthen call/dependency graphs, change-impact analysis, task planning, and evidence-backed project context.
- Safe code editing: preserve explicit approval, expected/proposed hashes, write locks, rollback, audit events, and user-run verification.
- Build/test feedback: verify the allowlisted compiler-check workflow and its security boundary; do not claim tests passed unless run.
- Asset/Blender/Game Studio: validate asset-agent pairing, Blender 5.x workflows, asset generation scripts, and game-development role/workflow catalogs with real end-to-end tests.
- Security and permissions: complete identity-bound authorization, capability enforcement (including knowledge acquisition), audit verification, and safe process-execution boundaries.
- Data integrity and lifecycle: migration tests, snapshot/restore safety, archive/retention, and garbage-collection safety.
- Memory and Cognitive Core: continue integrating Personality, Philosophy, Cognitive, and Behavioral engines within the existing roadmap, with evaluation evidence and user control.
- Deployment: validate Docker/Compose and OCI builds, backend/frontend integration, runtime configuration, and CI on the current branch.

## Next session execution order

1. Inspect the current code paths and logs for vector-index discovery and the 1,281-record discrepancy. Read-only first.
2. Restore and verify vector retrieval from existing files without embedding regeneration.
3. Profile BM25/vector/fusion latency and identify the dominant cost.
4. Fix the Korean request/response round trip with regression tests.
5. Improve response formatting behavior and frontend rendering with golden output tests.
6. Design and implement idempotent incremental Sync in the existing pipeline, with no-change and one-file-change tests.
7. Make startup attach the last validated active generation without running Sync.
8. Run the existing evaluation harness and update measured results.
9. Continue the remaining Phase 0-18 engineering roadmap, recording each item as planned, implemented, or verified.

## Verification status

The following are user-observed smoke-test results from 2026-11-22. They are not CI results:

- Four Windows services: HTTP HEALTHY.
- Knowledge pipeline: READY; active generation and manifest/chunks found; valid true.
- Knowledge search: five results returned; top Global Catalog result relevant.
- Search timing: one request measured 15,971 ms.
- Korean query round trip: response display was corrupted; root cause unknown.
- Hybrid Retrieval: not verified; prior error log reported no matching chunk embeddings.
- Full test suites, clean rebuild, and CI on this exact state: not run in this session.
