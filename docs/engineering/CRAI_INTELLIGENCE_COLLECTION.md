# CRAI Intelligence Knowledge Collection

## Scope

The 2026-12-04 local file inventory confirms that Rustc-Dev-Guide and Tokio already exist under \`Sources/Rust\`. The Engineering repositories, Blender Manual and Bevy v0.20.1 are also already collected. This collector therefore handles only the missing source groups: LLVM IR, Capstone, angr, Ghidra and Rust Atomics and Locks.

The collector places missing checkouts under:

\`\`\`text
Sources/Engineering/
├── Assembly/
│   ├── LLVM-IR/
│   └── Capstone/
├── ReverseEngineering/
│   ├── angr-doc/
│   └── Ghidra/
└── Concurrency/
    └── Rust-Atomics-and-Locks/
\`\`\`

Existing Rust compiler and Tokio material is reused in place:
- \`Sources/Rust/Rustc-Dev-Guide\`
- \`Sources/Rust/Tokio\`

The collector generates \`00-CRAI-INTELLIGENCE-SOURCE-CATALOG.md\` and \`CRAI_INTELLIGENCE_SOURCE_MANIFEST.json\`.

## Run

Only run the collector when one or more of the missing repositories are actually needed. It does not run Knowledge Sync.

\`\`\`powershell
.\scripts\Download-CRAIIntelligenceKnowledge.ps1
\`\`\`

After collection, run the separate incremental-only Sync against the existing local source tree:

\`\`\`powershell
.\scripts\Sync-CRAIKnowledge.ps1
\`\`\`

The Sync script does not clone, download, refresh or delete source repositories. It performs Embedding preflight, calls the backend \`POST /api/knowledge/sync\`, and verifies that Agent Engineering Rules remain searchable.

## Incremental Sync and embedding behavior

The backend incremental pipeline compares source state and reuses unchanged files, prior extraction results, chunks and embeddings where their identities still match. New/modified content is processed, and the generation is activated only after the retriever loads successfully.

Review the response fields \`stats\`, \`embeddings\` and \`incremental_reuse\`, especially \`added\`, \`modified\`, \`unchanged\`, \`generated_embeddings\`, \`reused_embeddings\`, \`total_chunk_embeddings\` and \`model_id\`. A successful HTTP response alone is not proof that new sources are searchable.

## Safety and repeatability

- Existing source directories are never cloned into a second location by this collector.
- Shallow, blob-filtered sparse clones limit unnecessary history and content.
- Existing repositories must have the expected origin. Dirty working trees are preserved and not updated.
- Clean checkouts update only through fetch plus fast-forward merge. No reset or force checkout is performed.
- A non-Git destination collision or mismatched remote fails closed.
- The script never executes downloaded code, binaries, installers or samples.
- Preserve upstream licenses and notices.
- The backend scanner must exclude Git metadata, build products, caches and binaries.

## Known scope boundary

The repository checkouts are real downloaded content; many publisher manuals are linked in the generated catalog rather than mirrored. Windows/Blender/GPU-specific behavior still requires local workstation validation.
