Start with **Knowledge Provenance** as the first vertical slice.

**Current implementation status: Partial (retrieval/citation locator only).**

- A retrieval-time provenance record now captures document ID, source path, chunk ID/index, and a SHA-256 digest of the retrieved chunk content.
- A deterministic provenance ID is attached to each context citation record and emitted alongside its K# evidence block.
- Generation ID and original source SHA-256 are explicitly absent at this boundary. This record is not yet a complete source-version or generation-level provenance chain.
- Focused unit tests cover stable IDs, content-change sensitivity, and explicit missing metadata. These tests are added but must be executed in the target build environment before the feature is marked Implemented.

Remaining work:

1. Carry the active Generation ID into retrieval results without breaking legacy index loading.
2. Resolve source SHA-256 from the matching immutable Generation manifest and validate document identity.
3. Preserve provenance through answer evaluation and persist claim-to-evidence links beyond the in-memory K# citation registry.
4. Add integration tests for source-to-chunk-to-retrieved-evidence lineage, legacy manifest compatibility, and generation isolation.
5. Measure overhead on incremental sync and retrieval.

Do not add speculative line/byte offsets until extraction and chunking can preserve them accurately. Do not label a chunk as fully provenance-verified when only its path is known.