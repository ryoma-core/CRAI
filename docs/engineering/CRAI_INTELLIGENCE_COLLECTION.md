# CRAI Intelligence Knowledge Collection

## Scope

The collector adds version-controlled, text-oriented references for Assembly, reverse engineering, compiler internals, Windows internals, concurrency, security, identity, and LLM retrieval/evaluation. Existing Engineering collection remains the owner of Rust Performance Book, Rust Reference, Rustonomicon, Criterion, Blender Manual, and glTF sources.

The new collector places checkouts under:

```text
Sources/Engineering/
├── Assembly/
│   ├── LLVM-IR/
│   └── Capstone/
├── ReverseEngineering/
│   ├── angr-doc/
│   └── Ghidra/
├── Compiler/
│   └── rustc-dev-guide/
├── OSInternals/
│   └── Linux-Kernel-Documentation/
└── Concurrency/
    ├── Rust-Atomics-and-Locks/
    └── Tokio/
```

It also generates `00-CRAI-INTELLIGENCE-SOURCE-CATALOG.md` and `CRAI_INTELLIGENCE_SOURCE_MANIFEST.json`. The catalog includes authoritative reference links for x86/x64, AMD64 ABI, Windows PE/COFF, PDB, DWARF, GDB/WinDbg/LLDB, QEMU, formal analysis, AD/Entra, and LLM evaluation.

## Run

Run source collection and indexing as two separate, explicit operations.

```powershell
# 1. Download/classify the new intelligence sources and run the existing source collector
.\scripts\Download-CRAIIntelligenceKnowledge.ps1

# 2. Run the existing incremental-only Knowledge Sync
.\scripts\Download-EngineeringKnowledge.ps1 -Sync

# Optional: collect only the newly added categorized repositories
.\scripts\Download-CRAIIntelligenceKnowledge.ps1 -SkipExistingEngineering
```

The first script only downloads sources and writes the catalog/manifest. It does not call any Knowledge API. The second command uses the already-existing `Download-EngineeringKnowledge.ps1 -Sync` workflow and the backend's `POST /api/knowledge/sync` endpoint. The backend explicitly selects `BuildMode::Incremental`; do not use `/api/knowledge/rebuild` for routine collection updates.

The default collector invokes `Download-EngineeringKnowledge.ps1` without `-Sync` to refresh the existing Rust/Blender/glTF materials and copy the Engineering policy documents. The separate second command runs that collector idempotently and then requests Incremental Sync. Use `-SkipExistingEngineering` if you want only the new repositories in the first step. Paths can be overridden with `-KnowledgeRoot` and `-SourceRoot`, or the existing CRAI environment variables.

## Incremental Sync and embedding behavior

The existing backend incremental pipeline compares source state and reuses unchanged files, prior extraction results, chunks, and embeddings where their identities still match. New/modified content is processed, and the generation is activated only after the retriever loads successfully.

The existing `-Sync` command prints the backend response and performs a Knowledge Search smoke test for the Agent Engineering Rules document. Review the response fields `stats`, `embeddings`, and `incremental_reuse`, especially `added`, `modified`, `unchanged`, `generated_embeddings`, `reused_embeddings`, `total_chunk_embeddings`, and `model_id`. A successful HTTP response alone is not proof that the new sources are searchable; run targeted searches for the new Assembly/Reverse Engineering sources after Sync.

No new embedding endpoint or alternate checkpoint mechanism is introduced by the collection script. The configured embedding provider and the existing checkpoint/reuse behavior remain owned by CRAI's current pipeline.

## Safety and repeatability

- Shallow, blob-filtered sparse clones limit unnecessary history and content.
- Existing repositories must have the expected origin. Dirty working trees are preserved and not updated.
- Clean checkouts update only through fetch plus fast-forward merge. No reset, force checkout, or local-change deletion is performed.
- A non-Git destination collision or mismatched remote fails closed.
- The script never executes downloaded code, binaries, installers, or samples.
- Preserve upstream licenses and notices. The collector does not make third-party content relicensable.
- Manuals, PDFs, model weights, videos, and binary datasets remain references unless a suitable extractor is explicitly supported.
- The backend scanner must exclude Git metadata, build products, caches, and binaries.

## Known scope boundary

The repository checkouts are real downloaded content; many publisher manuals are linked in the generated catalog rather than mirrored. This avoids blindly ingesting large PDFs or binary bundles and keeps source provenance clear. Windows/Blender/GPU-specific behavior still requires local workstation validation.
