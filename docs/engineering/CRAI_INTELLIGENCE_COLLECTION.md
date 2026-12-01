# CRAI Intelligence Knowledge Collection

## Scope

The collector adds version-controlled, text-oriented references for Assembly, reverse engineering, compiler internals, operating systems, concurrency, security, identity, and LLM retrieval/evaluation. Existing Engineering collection remains the owner of Rust Performance Book, Rust Reference, Rustonomicon, Criterion, Blender Manual, and glTF sources.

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

It also generates `00-CRAI-INTELLIGENCE-SOURCE-CATALOG.md` and `CRAI_INTELLIGENCE_SOURCE_MANIFEST.json`. The catalog includes authoritative reference links for x86/x64, AMD64 ABI, Windows PE/COFF, ELF, DWARF, GDB/WinDbg/LLDB, QEMU, formal analysis, AD/Entra, and LLM evaluation.

## Run

From the CRAI repository root in PowerShell:

```powershell
# Download/classify sources and generate the source manifest only
.\scripts\Download-CRAIIntelligenceKnowledge.ps1

# Only the newly added categorized repositories
.\scripts\Download-CRAIIntelligenceKnowledge.ps1 -SkipExistingEngineering

# Full collection, then incremental extraction/chunking/embedding/index publication
.\scripts\Download-CRAIIntelligenceKnowledge.ps1 -Sync

# Equivalent explicit alias
.\scripts\Download-CRAIIntelligenceKnowledge.ps1 -RunEmbedding
```

The default run invokes `Download-EngineeringKnowledge.ps1` after the additional source checkouts. Use `-SkipExistingEngineering` to collect only the new categorized repositories. Paths can be overridden with `-KnowledgeRoot` and `-SourceRoot`, or the existing CRAI environment variables.

## Embedding behavior

There is no separate local embedding command in this workflow. CRAI's incremental `POST /api/knowledge/sync` runs the configured pipeline, including extraction, chunking, and the embedding stage when `CRAI_EMBEDDING_URL` and `CRAI_EMBEDDING_MODEL` are configured. The embedding pipeline reuses existing vectors/checkpoints by chunk and model identity.

`-Sync` invokes only incremental Sync, prints the returned statistics, and performs a Knowledge Search smoke test. It does not invoke FullRebuild. Treat embedding as verified only when the returned stats show the expected model and generated/reused embedding counts, and the new source material is searchable. A successful HTTP response alone is not proof that vectors were generated.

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
